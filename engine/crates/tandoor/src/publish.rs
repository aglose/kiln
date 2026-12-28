//! Deterministic Maven publishing (`tandoor publish`) for JVM JARs and Android AARs.
use crate::{
    alone, engine, files, load, locked_targets, moving, solve, with_referenced_fixtures,
    engine::Engine,
    maven_metadata::{self, escape as xml_escape, Moment, Snapshot},
    server::Out,
    How, Problem,
};
use tandoor_xdl::project::{Bucket, Module, ModuleKind, On, Project, Scope, Variant};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use ureq::{
    http::{HeaderValue, Uri},
    tls::{RootCerts, TlsConfig},
    Agent,
};

#[derive(Debug, Default, Clone)]
pub struct PublishArgs {
    pub module: Option<String>,
    pub group: Option<String>,
    pub artifact: Option<String>,
    pub version: Option<String>,
    pub repo: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PomDep {
    group: String,
    artifact: String,
    version: String,
    scope: &'static str,
    packaging: Option<String>,
    classifier: Option<String>,
    exclusions: Vec<(String, String)>,
}

pub fn run(root: &Path, args: &PublishArgs, how: &How, held: &mut Option<Engine>, out: &Out) -> Result<(), String> {
    let started = Instant::now();
    let _guard = alone(root, out)?;
    let mut p = load(root)?;
    with_referenced_fixtures(&mut p);

    let repo = resolve_repo(args.repo.as_deref(), how.offline)?;
    let target = choose_library(&p, args.module.as_deref())?;
    let m = p.module(&target).ok_or_else(|| format!("there is no module {target}"))?;
    let v = select_variant(&p, m, how.variant.as_deref())?;
    let (group, artifact, version) = resolve_coordinates(&p, m, args)?;
    let packaging = if m.kind == ModuleKind::JvmLibrary { "jar" } else { "aar" };
    if version == "-SNAPSHOT" { return Err("a snapshot needs the version that it comes before, such as 1.2-SNAPSHOT".into()); }
    let moment = Moment::now()?;
    // A Prefab package in the AAR has the version that is published, also when the command line says it.
    if !crate::prefab::published(m).is_empty() { p.publishing.entry(target.clone()).or_default().version = Some(version.clone()); }

    let l = locked_targets(root, &mut p, &[(target.clone(), v.name.clone())], how, out)?;
    let notes = moving::warnings(&p, &l, &v.name)?;
    let e = engine(p, l, v, &target, held)?;
    e.notes.lock().unwrap().extend(notes);
    let m = e.module(&target)?;
    let (n, b) = e.fetch(&[m], how.offline)?;
    if n > 0 && !how.json {
        out('o', &format!("got {n} files, {:.1} MB, in {:.2} s", b as f32 / 1e6, started.elapsed().as_secs_f32()));
    }

    let built = match e.build_libraries(&[&target]) {
        Ok(b) => b,
        Err(f) => {
            let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect();
            let secs = started.elapsed().as_secs_f32();
            if how.json {
                let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
                let v = serde_json::json!({
                    "ok": false,
                    "seconds": secs,
                    "failed": f.iter().map(|(s, err)| serde_json::json!({ "step": s, "errors": list(&Problem::all(root, err)) })).collect::<Vec<_>>(),
                    "warnings": list(&notes),
                });
                out('o', &format!("{v:#}"));
                return Err(String::new());
            }
            return Err(f.iter().map(|(s, err)| format!("{s} failed:\n{}", Problem::all(root, err).iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n"));
        }
    };

    let (_, _, artifact_src) = &built.artifacts[0];
    let artifact_bytes = fs::read(artifact_src).map_err(files::err(artifact_src))?;
    let m = e.module(&target)?;
    let deps = collect_pom_deps(e, m)?;
    let pom_xml = render_pom(&group, &artifact, &version, packaging, &deps);
    let pom_bytes = pom_xml.as_bytes();

    // What the repository has is read before anything is written, so that a metadata file nobody can add to leaves it as it was.
    let folder = format!("{}/{artifact}", group.replace('.', "/"));
    let (all_path, one_path) = (format!("{folder}/{}", maven_metadata::FILE), format!("{folder}/{version}/{}", maven_metadata::FILE));
    let told = |path: &str, e: String| format!("{path}: {e}. Tandoor does not replace it");
    let all = maven_metadata::versions(repo.read(&all_path)?.as_deref(), &group, &artifact, &version, moment).map_err(|e| told(&all_path, e))?;
    let snapshot = version.ends_with("-SNAPSHOT").then(|| Snapshot::next(repo.read(&one_path)?.as_deref(), &group, &artifact, &version, moment).map_err(|e| told(&one_path, e))).transpose()?;
    let in_name = snapshot.as_ref().map_or(version.as_str(), |s| &s.value);

    let base = format!("{folder}/{version}/{artifact}-{in_name}");
    let (artifact_dest, artifact_sha256, artifact_md5) = repo.write_with_sums(&format!("{base}.{packaging}"), &artifact_bytes)?;
    let (pom_dest, pom_sha256, pom_md5) = repo.write_with_sums(&format!("{base}.pom"), pom_bytes)?;
    // Last, because they make the files known.
    let mut metadata_dest = vec![];
    if let Some(s) = &snapshot { metadata_dest.push(repo.write_with_sums(&one_path, s.metadata(&group, &artifact, &version, &[packaging, "pom"]).as_bytes())?.0); }
    metadata_dest.push(repo.write_with_sums(&all_path, all.as_bytes())?.0);

    let notes: Vec<Problem> = e.notes.lock().unwrap().iter().map(|n| Problem::of(root, n)).collect();
    let secs = started.elapsed().as_secs_f32();
    if how.json {
        let list = |l: &[Problem]| l.iter().map(Problem::json).collect::<Vec<_>>();
        let v = serde_json::json!({
            "ok": true,
            "module": target,
            "group": group,
            "artifact": artifact,
            "version": version,
            "snapshot": snapshot.as_ref().map(|s| &s.value),
            "packaging": packaging,
            "repo": repo.location(),
            "file": artifact_dest,
            "pom": pom_dest,
            "metadata": metadata_dest,
            "sha256": artifact_sha256,
            "md5": artifact_md5,
            "pomSha256": pom_sha256,
            "pomMd5": pom_md5,
            "planned": built.planned,
            "steps": built.ran.iter().map(|w| serde_json::json!({ "step": w.step, "why": w.why, "start": w.start, "seconds": w.took })).collect::<Vec<_>>(),
            "warnings": list(&notes),
            "seconds": secs,
        });
        out('o', &format!("{v:#}"));
    } else {
        for n in &notes { out('o', &format!("warning: {n}")); }
        if how.steps {
            for w in &built.ran { out('o', &format!("{:7.2} {:7.2}  {:44} {}", w.start, w.took, w.step, w.why)); }
        }
        out('o', &format!("published {group}:{artifact}:{version} ({packaging}), {} steps ran of {}, {secs:.2} s\n{}\n{}\n{}",
            built.ran.len(), built.planned, artifact_dest, pom_dest, metadata_dest.join("\n")));
    }
    Ok(())
}

fn choose_library(p: &Project, module: Option<&str>) -> Result<String, String> {
    if let Some(m) = module {
        let found = p.module(m).ok_or_else(|| format!("there is no module {m}"))?;
        if !matches!(found.kind, ModuleKind::AndroidLibrary | ModuleKind::JvmLibrary) || found.is_feature() || found.is_asset_pack() {
            return Err(format!("{} is not a library; only androidLibrary and jvmLibrary modules can be published", found.path));
        }
        return Ok(found.path.clone());
    }
    let libs = solve::libraries(p);
    match &libs[..] {
        [one] => Ok((*one).to_string()),
        [] => Err("this project has no library module to publish".into()),
        _ => Err(format!("which library? There are: {}", libs.join(", "))),
    }
}

fn select_variant(p: &Project, m: &Module, requested: Option<&str>) -> Result<Variant, String> {
    let all = m.variants();
    if let Some(n) = requested {
        return all.into_iter().find(|v| v.name == n).ok_or_else(|| {
            if m.android.is_none() {
                format!("{} is a JVM library and has no variant {n}", m.path)
            } else {
                format!("{} has no variant {n}. There are: {}", m.path, m.variants().iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", "))
            }
        });
    }
    if let Some(def) = p.default_variant.as_deref() {
        if let Some(found) = all.iter().find(|v| v.name == def) {
            return Ok(found.clone());
        }
    }
    all.into_iter().next().ok_or_else(|| format!("{} has no variants", m.path))
}

pub(crate) fn default_artifact(p: &Project, m: &Module) -> String {
    m.path.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or(&p.name).to_string()
}

fn validate_coord(kind: &str, val: &str) -> Result<(), String> {
    let bad = val.is_empty()
        || val == "."
        || val.contains("..")
        || val.contains(['/', '\\', ':', '\0'])
        || val.chars().any(|c| c.is_whitespace())
        || !val.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
        || (kind == "group" && val.split('.').any(str::is_empty));
    if bad {
        return Err(format!("invalid Maven {kind} \"{val}\""));
    }
    Ok(())
}

fn resolve_coordinates(p: &Project, m: &Module, args: &PublishArgs) -> Result<(String, String, String), String> {
    let meta = p.publishing(&m.path);
    let group = args.group.as_deref()
        .or_else(|| meta.and_then(|x| x.group.as_deref()))
        .ok_or_else(|| format!("{}: missing Maven group (pass --group or set publishing {{ group \"...\" }})", m.path))?
        .to_string();
    let artifact = args.artifact.as_deref()
        .or_else(|| meta.and_then(|x| x.artifact.as_deref()))
        .map(String::from)
        .unwrap_or_else(|| default_artifact(p, m));
    let version = args.version.as_deref()
        .or_else(|| meta.and_then(|x| x.version.as_deref()))
        .ok_or_else(|| format!("{}: missing Maven version (pass --version or set publishing {{ version \"...\" }})", m.path))?
        .to_string();
    validate_coord("group", &group)?;
    validate_coord("artifact", &artifact)?;
    validate_coord("version", &version)?;
    Ok((group, artifact, version))
}

enum Repository {
    Local(PathBuf),
    Remote { url: String, agent: Agent, auth: HeaderValue },
}

impl Repository {
    fn location(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Local(dir) => dir.to_string_lossy(),
            Self::Remote { url, .. } => url.as_str().into(),
        }
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> Result<String, String> {
        match self {
            Self::Local(dir) => {
                let dest = dir.join(relative);
                files::write(&dest, bytes)?;
                Ok(dest.display().to_string())
            }
            Self::Remote { url, agent, auth } => {
                let dest = format!("{url}/{relative}");
                let response = agent.put(&dest)
                    .header("Authorization", auth.clone())
                    .header("Content-Type", "application/octet-stream")
                    .send(bytes)
                    .map_err(|e| failed("PUT", relative, e))?;
                let status = response.status();
                if !status.is_success() { return Err(refused("PUT", relative, status)); }
                Ok(dest)
            }
        }
    }

    /// Also its checksums, which it gives back after the place.
    fn write_with_sums(&self, relative: &str, bytes: &[u8]) -> Result<(String, String, String), String> {
        let (dest, sha256, md5) = (self.write(relative, bytes)?, sha256_hex(bytes), md5_hex(bytes));
        self.write(&format!("{relative}.sha256"), sha256.as_bytes())?;
        self.write(&format!("{relative}.md5"), md5.as_bytes())?;
        Ok((dest, sha256, md5))
    }

    /// `None` only if the repository says that there is no such file. Anything else could be a file that must not be replaced.
    fn read(&self, relative: &str) -> Result<Option<Vec<u8>>, String> {
        match self {
            Self::Local(dir) => {
                let file = dir.join(relative);
                match fs::read(&file) {
                    Ok(b) => Ok(Some(b)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(files::err(&file)(e)),
                }
            }
            Self::Remote { url, agent, auth } => {
                let mut response = agent.get(&format!("{url}/{relative}"))
                    .header("Authorization", auth.clone())
                    // What a proxy in between remembers may be older than the last publication.
                    .header("Cache-Control", "no-cache")
                    .call()
                    .map_err(|e| failed("GET", relative, e))?;
                match response.status() {
                    s if s.as_u16() == 200 => response.body_mut().read_to_vec().map(Some).map_err(|e| failed("GET", relative, e)),
                    s if matches!(s.as_u16(), 404 | 410) => Ok(None),
                    s => Err(refused("GET", relative, s)),
                }
            }
        }
    }
}

/// A server can reflect a secret in a response or a redirect, so nothing of them is repeated.
fn failed(method: &str, relative: &str, e: ureq::Error) -> String {
    let reason = match e {
        ureq::Error::Timeout(_) => "request timed out",
        ureq::Error::HostNotFound => "repository host not found",
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "TLS verification or connection failed",
        _ => "request failed",
    };
    format!("Maven {method} {relative}: {reason}")
}
fn refused(method: &str, relative: &str, status: ureq::http::StatusCode) -> String {
    let hint = if status.is_redirection() { " (redirects are not followed)" } else { "" };
    format!("Maven {method} {relative}: HTTP {}{hint}", status.as_u16())
}

fn authorization() -> Result<HeaderValue, String> {
    let read = |name| match std::env::var(name) {
        Ok(value) if !value.is_empty() && !value.chars().any(char::is_control) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        _ => Err(format!("{name} must be non-empty, single-line UTF-8")),
    };
    let value = match (read("TANDOOR_PUBLISH_USER")?, read("TANDOOR_PUBLISH_PASSWORD")?, read("TANDOOR_PUBLISH_TOKEN")?) {
        (Some(user), Some(password), None) if !user.contains(':') => {
            format!("Basic {}", tandoor_resolve::net::base64(format!("{user}:{password}").as_bytes()))
        }
        (Some(user), _, _) if user.contains(':') => return Err("TANDOOR_PUBLISH_USER cannot contain ':'".into()),
        (None, None, Some(token)) if token.bytes().all(|b| b.is_ascii_graphic()) => format!("Bearer {token}"),
        (None, None, Some(_)) => return Err("TANDOOR_PUBLISH_TOKEN must be ASCII without whitespace".into()),
        _ => return Err("for a remote Maven repository set either TANDOOR_PUBLISH_USER and TANDOOR_PUBLISH_PASSWORD or TANDOOR_PUBLISH_TOKEN".into()),
    };
    let mut auth = HeaderValue::from_str(&value).map_err(|_| "invalid Maven credentials")?;
    auth.set_sensitive(true);
    Ok(auth)
}

pub fn is_remote(raw: &str) -> bool {
    !raw.starts_with("file://") && (raw.contains("://") || raw.starts_with("http:") || raw.starts_with("https:"))
}

fn remote_url(raw: &str) -> Result<String, String> {
    // Never quote the input in errors, even when an attempted login made it invalid.
    let invalid = "invalid Maven repository URL; use HTTPS without credentials, query or fragment";
    if raw.contains(['@', '?', '#', '\\']) || raw.chars().any(char::is_control) {
        return Err(invalid.into());
    }
    let uri: Uri = raw.parse().map_err(|_| invalid)?;
    let authority = uri.authority().ok_or(invalid)?;
    let host = authority.host();
    if host.is_empty() || (authority.as_str() != host && authority.port_u16().is_none()) {
        return Err(invalid.into());
    }
    let url = raw.trim_end_matches('/');
    if url.starts_with("http://") {
        // Pin localhost to loopback even if the system resolver has been reconfigured.
        if host.eq_ignore_ascii_case("localhost") {
            return Ok(url.replacen(host, "127.0.0.1", 1));
        }
        if !host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()) && host != "[::1]" {
            return Err("remote Maven publishing requires HTTPS except on loopback".into());
        }
    } else if !url.starts_with("https://") {
        return Err(invalid.into());
    }
    Ok(url.to_string())
}

fn resolve_repo(raw: Option<&str>, offline: bool) -> Result<Repository, String> {
    let Some(raw) = raw else {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())
            .ok_or("cannot locate default local Maven repository (~/.m2/repository): HOME is not set; pass --repo <dir>")?;
        return Ok(Repository::Local(PathBuf::from(home).join(".m2/repository")));
    };
    if !is_remote(raw) {
        let dir = raw.strip_prefix("file://").unwrap_or(raw);
        if raw.starts_with("file://") && dir.split('/').next().unwrap_or("").contains('@') {
            return Err("file repository URLs must not contain credentials".into());
        }
        if dir.is_empty() { return Err("--repo needs a directory path".into()); }
        return Ok(Repository::Local(dir.into()));
    }
    if offline { return Err("cannot publish to a remote Maven repository with --offline".into()); }
    let url = remote_url(raw)?;
    let auth = authorization()?;
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
    let mut config = Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0).max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent("tandoor");
    if url.starts_with("http://") {
        // A proxy would take the cleartext loopback exception off this machine.
        config = config.proxy(None);
    }
    Ok(Repository::Remote { url, agent: config.build().into(), auth })
}

fn collect_pom_deps(e: &Engine, m: &Module) -> Result<Vec<PomDep>, String> {
    let v = e.variant(m);
    let mut resolved: Vec<PomDep> = vec![];
    let locked_version = |group: &str, name: &str| -> Option<String> {
        let prefix = format!("{group}:{name}:");
        for kind in ["runtime", "compile"] {
            for entry in e.libs(kind, m) {
                if let Some(tail) = entry.strip_prefix(&prefix) {
                    let ver = tail.split('#').next().unwrap_or(tail);
                    if !ver.is_empty() { return Some(ver.to_string()); }
                }
            }
        }
        None
    };

    for d in m.dependencies_in(Scope::Main, &v) {
        let scope = match d.bucket {
            Bucket::Api => "compile",
            Bucket::Implementation | Bucket::RuntimeOnly => "runtime",
            Bucket::RuntimeClasspath | Bucket::CompileOnly | Bucket::CompileOnlyApi | Bucket::Ksp | Bucket::Kapt | Bucket::AnnotationProcessor => continue,
        };
        let mut exclusions: Vec<(String, String)> = if !d.transitive {
            vec![("*".into(), "*".into())]
        } else {
            d.exclude.iter().map(|(g, a)| (g.clone(), a.clone().unwrap_or_else(|| "*".into()))).collect()
        };
        exclusions.sort();
        exclusions.dedup();

        let (group, artifact, version, packaging, classifier) = match &d.on {
            On::Platform(_) => continue,
            On::File(f) => {
                return Err(format!("cannot publish {}: local file dependency \"{f}\" cannot be represented in a Maven POM", m.path));
            }
            On::Module(dep_path) => {
                let dep = e.module(dep_path)?;
                let meta = e.p.publishing(dep_path);
                let g = meta.and_then(|x| x.group.as_deref()).ok_or_else(|| {
                    format!("cannot publish {}: project dependency {dep_path} has no publishing coordinates; add `publishing {{ group \"...\", version \"...\" }}` to {}", m.path, dep.file)
                })?;
                let ver = meta.and_then(|x| x.version.as_deref()).ok_or_else(|| {
                    format!("cannot publish {}: project dependency {dep_path} has no publishing version; set `publishing {{ version \"...\" }}` in {}", m.path, dep.file)
                })?;
                let art = meta.and_then(|x| x.artifact.as_deref()).map(String::from)
                    .unwrap_or_else(|| default_artifact(&e.p, dep));
                validate_coord("group", g)?;
                validate_coord("artifact", &art)?;
                validate_coord("version", ver)?;
                (g.to_string(), art, ver.to_string(), None, None)
            }
            On::Library(l) => {
                let ver = locked_version(&l.group, &l.name)
                    .or_else(|| l.version.as_deref().map(|s| s.trim_end_matches("!!").to_string()))
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{}: cannot determine resolved version for dependency {}:{}", m.path, l.group, l.name))?;
                let packaging = d.artifact.as_ref().map(|a| a.extension.clone()).filter(|e| e != "jar");
                let classifier = d.artifact.as_ref().and_then(|a| a.classifier.clone());
                (l.group.clone(), l.name.clone(), ver, packaging, classifier)
            }
        };

        if let Some(existing) = resolved.iter_mut().find(|x| {
            x.group == group && x.artifact == artifact && x.packaging == packaging && x.classifier == classifier
        }) {
            if scope == "compile" {
                existing.scope = "compile";
            }
        } else {
            resolved.push(PomDep { group, artifact, version, scope, packaging, classifier, exclusions });
        }
    }
    Ok(resolved)
}

fn render_pom(group: &str, artifact: &str, version: &str, packaging: &str, deps: &[PomDep]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<project xmlns=\"http://maven.apache.org/POM/4.0.0\"\n");
    s.push_str("         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n");
    s.push_str("         xsi:schemaLocation=\"http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd\">\n");
    s.push_str("  <modelVersion>4.0.0</modelVersion>\n");
    let _ = writeln!(s, "  <groupId>{}</groupId>", xml_escape(group));
    let _ = writeln!(s, "  <artifactId>{}</artifactId>", xml_escape(artifact));
    let _ = writeln!(s, "  <version>{}</version>", xml_escape(version));
    let _ = writeln!(s, "  <packaging>{}</packaging>", xml_escape(packaging));
    if !deps.is_empty() {
        s.push_str("  <dependencies>\n");
        for d in deps {
            s.push_str("    <dependency>\n");
            let _ = writeln!(s, "      <groupId>{}</groupId>", xml_escape(&d.group));
            let _ = writeln!(s, "      <artifactId>{}</artifactId>", xml_escape(&d.artifact));
            let _ = writeln!(s, "      <version>{}</version>", xml_escape(&d.version));
            if let Some(pkg) = &d.packaging {
                let _ = writeln!(s, "      <type>{}</type>", xml_escape(pkg));
            }
            if let Some(cls) = &d.classifier {
                let _ = writeln!(s, "      <classifier>{}</classifier>", xml_escape(cls));
            }
            let _ = writeln!(s, "      <scope>{}</scope>", d.scope);
            if !d.exclusions.is_empty() {
                s.push_str("      <exclusions>\n");
                for (eg, ea) in &d.exclusions {
                    s.push_str("        <exclusion>\n");
                    let _ = writeln!(s, "          <groupId>{}</groupId>", xml_escape(eg));
                    let _ = writeln!(s, "          <artifactId>{}</artifactId>", xml_escape(ea));
                    s.push_str("        </exclusion>\n");
                }
                s.push_str("      </exclusions>\n");
            }
            s.push_str("    </dependency>\n");
        }
        s.push_str("  </dependencies>\n");
    }
    s.push_str("</project>\n");
    s
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// RFC 1321 MD5 digest in lowercase hex, for Maven `.md5` sidecars.
pub(crate) fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in chunk.chunks_exact(4).enumerate() {
            m[i] = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(tmp.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for w in [a0, b0, c0, d0] {
        for byte in w.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(md5_hex(b"abcdefghijklmnopqrstuvwxyz"), "c3fcd3d76192e4007dfb496cca67e13b");
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
    }

    #[test]
    fn repository_locations() {
        for path in ["/tmp/m2", "file:///tmp/m2"] {
            assert_eq!(resolve_repo(Some(path), true).unwrap().location(), "/tmp/m2");
        }
        assert!(resolve_repo(Some(""), false).is_err());
        assert!(resolve_repo(Some("file://user:secret@server/repo"), false).is_err());
        assert!(resolve_repo(Some("https:/repo.example/m2"), false).is_err());
        assert!(resolve_repo(Some("https://repo.example/m2"), true).is_err());
        assert_eq!(remote_url("https://repo.example/m2/").unwrap(), "https://repo.example/m2");
        assert_eq!(remote_url("http://localhost:1234").unwrap(), "http://127.0.0.1:1234");
        assert!(remote_url("http://127.0.0.2").is_ok());
        assert!(remote_url("http://[::1]:8000/m2").is_ok());
        for url in [
            "ftp://repo.example", "http://repo.example", "HTTP://repo.example", "http://127.0.0.1.example",
            "http://localhost.example", "http://[::2]", "http://localhost:99999",
            "https:///m2", "https://repo.example:bad", "https://user:secret@repo.example",
            "https://repo.example/m2?secret", "https://repo.example/m2#secret",
            "http://localhost@repo.example", "http://localhost\\@repo.example",
        ] {
            assert!(!remote_url(url).unwrap_err().contains("secret"), "{url}");
        }
    }

    #[test]
    fn pom_renders_packaging_scopes_and_exclusions_deterministically() {
        let deps = vec![
            PomDep {
                group: "org.jetbrains.kotlin".into(),
                artifact: "kotlin-stdlib".into(),
                version: "2.3.0".into(),
                scope: "compile",
                packaging: None,
                classifier: None,
                exclusions: vec![],
            },
            PomDep {
                group: "com.example".into(),
                artifact: "helper".into(),
                version: "1.2.3".into(),
                scope: "runtime",
                packaging: Some("aar".into()),
                classifier: None,
                exclusions: vec![("org.bad".into(), "*".into())],
            },
        ];
        let xml = render_pom("com.example.sdk", "ui-lib", "2.0.0", "aar", &deps);
        assert!(xml.contains("<packaging>aar</packaging>"), "{xml}");
        assert!(xml.contains("<scope>compile</scope>"), "{xml}");
        assert!(xml.contains("<scope>runtime</scope>"), "{xml}");
        assert!(xml.contains("<type>aar</type>"), "{xml}");
        assert!(xml.contains("<groupId>org.bad</groupId>"), "{xml}");
        // Verify tandoor-resolve's POM parser reads back our generated POM cleanly.
        let get = |_: &str, _: &str, _: &str| Err::<std::sync::Arc<str>, _>("unused".into());
        let pom = tandoor_resolve::pom::Pom::read(&xml, &get).unwrap();
        assert_eq!((pom.group.as_str(), pom.name.as_str(), pom.version.as_str()), ("com.example.sdk", "ui-lib", "2.0.0"));
        let comp = pom.component(&get, 0).unwrap();
        assert_eq!(comp.variants[0].deps.len(), 1); // compile only has kotlin-stdlib
        assert_eq!(comp.variants[1].deps.len(), 2); // runtime has both
    }

    #[test]
    fn coordinates_prefer_cli_and_default_artifact_from_module_or_root_name() {
        let root = std::env::temp_dir().join(format!("tandoor-pub-coords-{}", files::unique()));
        files::write(&root.join("tandoor.xdl"), br#"project {
  name "root-sdk"
  tools { kotlin "2.3.0" }
}

jvmLibrary {
  publishing { group "com.example.root", version "1.0.0" }
}
"#).unwrap();
        files::write(&root.join("sub/tandoor.xdl"), br#"jvmLibrary {
  publishing { group "com.example.sub", artifact "custom-sub", version "2.0.0" }
}
"#).unwrap();
        let p = tandoor_xdl::load(&root, &[]).unwrap();
        let root_mod = p.module(":").unwrap();
        let sub_mod = p.module(":sub").unwrap();

        let empty = PublishArgs::default();
        assert_eq!(
            resolve_coordinates(&p, root_mod, &empty).unwrap(),
            ("com.example.root".into(), "root-sdk".into(), "1.0.0".into())
        );
        assert_eq!(
            resolve_coordinates(&p, sub_mod, &empty).unwrap(),
            ("com.example.sub".into(), "custom-sub".into(), "2.0.0".into())
        );
        let cli = PublishArgs {
            group: Some("org.override".into()),
            artifact: Some("cli-art".into()),
            version: Some("3.4.5".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_coordinates(&p, sub_mod, &cli).unwrap(),
            ("org.override".into(), "cli-art".into(), "3.4.5".into())
        );
        files::remove(&root).unwrap();
    }
}
