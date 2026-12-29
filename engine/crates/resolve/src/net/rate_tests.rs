//! Exercise the real HTTP limiter with loopback repositories and no environment proxy.
use super::{Agent, Failure, Net, Ordering};
use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(10);
type ResultRx = mpsc::Receiver<Result<Option<Vec<u8>>, Failure>>;

fn client() -> Arc<Net> {
    let mut net = Net::new(false, vec![]);
    net.agent = Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(LIMIT))
        .build()
        .into();
    Arc::new(net)
}

struct Repo {
    listener: TcpListener,
    host: String,
}

impl Repo {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let host = listener.local_addr().unwrap().to_string();
        Self { listener, host }
    }

    // Run only the GET on a worker so a stalled limiter cannot hang the test runner.
    fn get(&self, net: &Arc<Net>, path: &str) -> ResultRx {
        let url = format!("http://{}{path}", self.host);
        let net = Arc::clone(net);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(net.get(&url));
        });
        rx
    }

    fn receive(&self) -> (String, TcpStream) {
        let deadline = Instant::now() + LIMIT;
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no request arrived");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let mut lines = BufReader::new(&stream).lines();
        let request = lines.next().unwrap().unwrap();
        assert!(lines.any(|line| line.unwrap().is_empty()));
        let path = request.split_whitespace().nth(1).unwrap().to_owned();
        (path, stream)
    }

    fn no_pending(&self) {
        assert_eq!(
            self.listener.accept().unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
}

fn answer(mut socket: TcpStream, status: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn a_late_request_shares_the_cooldown_and_only_one_probe_runs() {
    let net = client();
    let repo = Repo::new();
    let other = Repo::new();
    let first = repo.get(&net, "/a");
    let (path, socket) = repo.receive();
    assert_eq!(path, "/a");
    let start = Instant::now();
    answer(socket, "429 Too Many Requests\r\nRetry-After: 1", "");

    // Synchronize with the client recording the refusal, not just the server
    // writing it. The next call must see the same host-wide deadline.
    while !net
        .busy
        .lock()
        .unwrap()
        .get(&repo.host)
        .is_some_and(|host| host.cooling())
    {
        assert!(start.elapsed() < LIMIT, "429 did not start a cooldown");
        thread::sleep(Duration::from_millis(2));
    }
    let late = repo.get(&net, "/b");
    let (probe, socket) = repo.receive();
    assert!(
        start.elapsed() >= Duration::from_secs(1),
        "request escaped the cooldown"
    );
    assert!(probe == "/a" || probe == "/b");

    // Keep the probe open. An unrelated authority can finish while every
    // other request to this one is still blocked, regardless of thread order.
    let independent = other.get(&net, "/other");
    let (path, independent_socket) = other.receive();
    assert_eq!(path, "/other");
    answer(independent_socket, "200 OK", "other");
    assert_eq!(
        independent.recv_timeout(LIMIT).unwrap().unwrap().unwrap(),
        b"other"
    );
    repo.no_pending();
    assert_eq!(net.requests.load(Ordering::Relaxed), 3);

    answer(socket, "200 OK", &probe);
    let (next, socket) = repo.receive();
    assert_eq!(next, if probe == "/a" { "/b" } else { "/a" });
    answer(socket, "200 OK", &next);
    assert_eq!(first.recv_timeout(LIMIT).unwrap().unwrap().unwrap(), b"/a");
    assert_eq!(late.recv_timeout(LIMIT).unwrap().unwrap().unwrap(), b"/b");

    let missing = repo.get(&net, "/absent");
    let (path, socket) = repo.receive();
    assert_eq!(path, "/absent");
    answer(socket, "404 Not Found", "");
    assert_eq!(missing.recv_timeout(LIMIT).unwrap().unwrap(), None);
    assert_eq!(net.requests.load(Ordering::Relaxed), 5);
}

#[test]
fn retry_after_beyond_the_budget_is_down_not_missing() {
    let net = client();
    let repo = Repo::new();
    let result = repo.get(&net, "/artifact");
    let (_, socket) = repo.receive();
    answer(socket, "429 Too Many Requests\r\nRetry-After: 120", "");
    assert!(matches!(
        result.recv_timeout(LIMIT).unwrap(),
        Err(Failure::Down(_))
    ));
    repo.no_pending();
    assert_eq!(net.requests.load(Ordering::Relaxed), 1);
}
