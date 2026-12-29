//! Getting files from repositories, many at a time but politely, and keeping them.
use std::{collections::HashMap, fs, io::Read, path::{Path, PathBuf}, sync::{atomic::{AtomicU32, AtomicU64, Ordering}, Condvar, Mutex}, time::{Duration, Instant}};
use ureq::{http::StatusCode, tls::{RootCerts, TlsConfig}, Agent};

mod limit;
#[cfg(test)]
mod rate_tests;

/// Requests at the same time to one host. Maven Central turns clients away that ask for much more.
const AT_ONCE: usize = 24;
pub struct Net { agent: Agent, busy: Mutex<HashMap<String, limit::Host>>, free: Condvar, pub offline: bool, pub requests: AtomicU32, pub bytes: AtomicU64, access: Vec<Access> }
/// What a private repository wants to see. Never written anywhere.
pub struct Access { pub under: String, pub header: (String, String) }

fn unique() -> String { use std::hash::{BuildHasher, Hasher}; static N: AtomicU32 = AtomicU32::new(0); format!("{:016x}-{}", std::hash::RandomState::new().build_hasher().finish(), N.fetch_add(1, Ordering::Relaxed)) }
/// Written beside its place and then moved, so that nobody sees half a file.
pub fn write(p: &Path, b: &[u8]) -> Result<(), String> {
    let e = |e: std::io::Error| format!("{}: {e}", p.display()); if let Some(d) = p.parent() { fs::create_dir_all(d).map_err(e)?; } let t = p.with_file_name(format!(".{}.new", unique())); fs::write(&t, b).map_err(e)?; fs::rename(&t, p).map_err(e)
}
pub fn sha256(b: &[u8]) -> String { use sha2::Digest; sha2::Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect() }

pub fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| { let n = c.iter().fold(0u32, |n, &x| n << 8 | x as u32) << (8 * (3 - c.len())); (0..4).map(move |i| if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' }) }).collect()
}
impl Net {
    pub fn new(offline: bool, access: Vec<Access>) -> Net {
        // The system's certificates, because companies often add their own.
        let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
        let c = Agent::config_builder().tls_config(tls).http_status_as_error(false).max_idle_connections_per_host(AT_ONCE).max_idle_connections(64).timeout_connect(Some(Duration::from_secs(15))).timeout_recv_response(Some(Duration::from_secs(30))).user_agent("tandoor").build();
        Net { agent: c.into(), busy: Default::default(), free: Condvar::new(), offline, requests: AtomicU32::new(0), bytes: AtomicU64::new(0), access }
    }
    /// The content, or None if the server says that there is no such file. Anything else is an error: a repository that does not answer must not look like one without the library.
    pub fn get(&self, url: &str) -> Result<Option<Vec<u8>>, Failure> {
        if let Some(p) = url.strip_prefix("file://").or_else(|| url.strip_prefix("file:").filter(|p| p.starts_with('/') && !p.starts_with("//"))) { return match fs::read(p) { Ok(b) => Ok(Some(b)), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None), Err(e) => Err(Failure::Down(format!("{p}: {e}"))) }; }
        if self.offline { return Err(Failure::Down(format!("{url} is needed, and this build may not use the network"))); }
        let host = url.split('/').nth(2).unwrap_or("").to_ascii_lowercase();
        let deadline = Instant::now() + limit::BUDGET;
        let mut last = String::new();
        const ATTEMPTS: u32 = 6;
        for round in 0..ATTEMPTS {
            {
                let mut hosts = self.busy.lock().unwrap();
                hosts.entry(host.clone()).or_default();
                loop {
                    match hosts.get_mut(&host).unwrap().admit(Instant::now(), deadline) {
                        limit::Admission::Start => break,
                        limit::Admission::Wait(Some(wait)) => hosts = self.free.wait_timeout(hosts, wait).unwrap().0,
                        limit::Admission::Wait(None) => hosts = self.free.wait(hosts).unwrap(),
                        limit::Admission::Exhausted => return Err(Failure::Down(format!("{url}: HTTP 429 retry budget exhausted"))),
                    }
                }
            }
            let r = self.once(url);
            // Release the slot and publish any cooldown together, even on the last attempt.
            self.busy.lock().unwrap().get_mut(&host).unwrap().finish(Instant::now(), &r);
            self.free.notify_all();
            let wait = match r {
                Ok(Reply::Content(b)) => return Ok(Some(b)),
                Ok(Reply::Nothing) => return Ok(None),
                Ok(Reply::Refused(e)) => return Err(Failure::Refused(e)),
                Ok(Reply::Throttled(_, e)) => {
                    if round + 1 == ATTEMPTS {
                        last = self.busy.lock().unwrap()[&host].final_throttle(Instant::now(), e);
                    }
                    continue;
                }
                Ok(Reply::Later(s, e)) => { last = e; s }
                Err(e) => { last = e; None }
            };
            if round + 1 == ATTEMPTS { break; }
            // Not all at the same moment again.
            let own = 250u64 << round; let jitter = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as u64) % (own / 2); std::thread::sleep(wait.map_or(Duration::from_millis(own + jitter), |s| Duration::from_millis(s.min(60) * 1000 + jitter)));
        }
        Err(Failure::Down(format!("{url}: {last}")))
    }
    fn once(&self, url: &str) -> Result<Reply, String> {
        if std::env::var_os("TANDOOR_LOG_REQUESTS").is_some() { eprintln!("GET {url}"); } self.requests.fetch_add(1, Ordering::Relaxed); let mut at = url.to_string(); let mut hops = 0;
        let (mut r, s) = loop {
            // A login goes to the repository it is for, and not along to where that sends us.
            let q = self.agent.get(&at); let own = self.access.iter().filter(|a| at.starts_with(&a.under)).max_by_key(|a| a.under.len());
            let r = match own { Some(a) => q.config().max_redirects(0).max_redirects_will_error(false).build().header(&a.header.0, &a.header.1), None => q }.call().map_err(|e| e.to_string())?; let s = r.status();
            let to = r.headers().get("location").and_then(|l| l.to_str().ok()).filter(|_| own.is_some() && s.is_redirection()); let Some(to) = to else { break (r, s) }; hops += 1; if hops > 5 { return Err("too many redirects".into()); }
            let start = at.find("://").map_or(0, |i| i + 3); let host = at[start..].find('/').map_or(at.len(), |i| start + i); let next = if to.contains("://") { to.to_string() } else if to.starts_with('/') { format!("{}{to}", &at[..host]) } else { return Err(format!("the server sends us to {to}")); };
            if at.starts_with("https://") && !next.starts_with("https://") { return Err(format!("the server sends us to {next}, which is not https")); } at = next;
        };
        Ok(match s {
            StatusCode::OK => { let mut b = vec![]; r.body_mut().as_reader().read_to_end(&mut b).map_err(|e| e.to_string())?; self.bytes.fetch_add(b.len() as u64, Ordering::Relaxed); Reply::Content(b) }
            StatusCode::NOT_FOUND | StatusCode::GONE => Reply::Nothing,
            StatusCode::TOO_MANY_REQUESTS => {
                let after = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::trim)
                    .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                    .map(|v| v.parse().unwrap_or(u64::MAX));
                Reply::Throttled(after, format!("the server says {s}"))
            }
            StatusCode::REQUEST_TIMEOUT => Reply::Later(r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()), format!("the server says {s}")),
            s if s.is_server_error() => Reply::Later(None, format!("the server says {s}")),
            s => Reply::Refused(format!("{url}: the server says {s}")),
        })
    }
}
/// `Refused`: this repository will not give this file, but another one may. `Down`: nobody can say what it has.
#[derive(Debug, Clone)] pub enum Failure { Refused(String), Down(String) }
impl std::fmt::Display for Failure { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { let (Failure::Refused(s) | Failure::Down(s)) = self; f.write_str(s) } }
enum Reply { Content(Vec<u8>), Nothing, Throttled(Option<u64>, String), Later(Option<u64>, String), Refused(String) }

/// Runs `work` for each item on up to `threads` threads. Work may add more items.
pub fn spread<T: Send>(first: Vec<T>, threads: usize, work: impl Fn(T, &dyn Fn(T)) + Sync) {
    let q = Mutex::new((first, 0usize)); let more = Condvar::new();
    std::thread::scope(|s| for _ in 0..threads { std::thread::Builder::new().stack_size(1 << 20).spawn_scoped(s, || loop {
        let t = { let mut g = q.lock().unwrap(); loop { if let Some(t) = g.0.pop() { g.1 += 1; break t; } if g.1 == 0 { return; } g = more.wait(g).unwrap(); } };
        // Also when `work` panics, or the others would wait for ever.
        struct Done<'a, T>(&'a Mutex<(Vec<T>, usize)>, &'a Condvar); impl<T> Drop for Done<'_, T> { fn drop(&mut self) { self.0.lock().unwrap_or_else(|e| e.into_inner()).1 -= 1; self.1.notify_all(); } }
        let _d = Done(&q, &more); work(t, &|n| { q.lock().unwrap().0.push(n); more.notify_one(); });
    }).expect("a thread"); });
}
pub fn below(dir: &Path, url: &str) -> PathBuf { let u = url.split_once("://").map_or(url, |x| x.1); u.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..").fold(dir.to_path_buf(), |d, p| d.join(p)) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn work_may_add_work() { let n = AtomicU32::new(0); spread(vec![4u32, 4], 8, |t, add| { n.fetch_add(1, Ordering::Relaxed); if t > 0 { add(t - 1); add(t - 1); } }); assert_eq!(n.load(Ordering::Relaxed), 62); }
    #[test] fn a_path_stays_below() { assert_eq!(below(Path::new("/s"), "https://h/a/../../b"), Path::new("/s/h/a/b")); }
    #[test] fn logins() { for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("user:pässword", "dXNlcjpww6Rzc3dvcmQ=")] { assert_eq!(base64(a.as_bytes()), b); } }
    /// A login must not travel to another host, and the file must arrive all the same.
    #[test] fn a_login_stays_at_home() {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener}; let (a, b) = (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap()); let (pa, pb) = (a.local_addr().unwrap().port(), b.local_addr().unwrap().port());
        let one = |l: TcpListener, answer: String| std::thread::spawn(move || { let (mut s, _) = l.accept().unwrap(); let head: Vec<String> = BufReader::new(s.try_clone().unwrap()).lines().map(|l| l.unwrap()).take_while(|l| !l.is_empty()).collect(); s.write_all(answer.as_bytes()).unwrap(); head.join("\n").to_lowercase() });
        let first = one(a, format!("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{pb}/there\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")); let second = one(b, "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi".into());
        let mut n = Net::new(false, vec![Access { under: format!("http://127.0.0.1:{pa}/m2/"), header: ("Private-Token".into(), "secret".into()) }]); n.agent = Agent::config_builder().http_status_as_error(false).proxy(None).build().into();
        assert_eq!(n.get(&format!("http://127.0.0.1:{pa}/m2/x")).unwrap().unwrap(), b"hi"); assert!(first.join().unwrap().contains("private-token: secret")); let s = second.join().unwrap(); assert!(s.contains("get /there") && !s.contains("secret"), "{s}");
    }
    #[test] fn a_missing_file_is_not_an_error() { let n = Net::new(true, vec![]); assert_eq!(n.get("file:///no/such/file").unwrap(), None); assert_eq!(n.get("file:/no/such/file").unwrap(), None); assert!(n.get("https://example.invalid/x").is_err()); }
}
