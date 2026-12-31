//! Read-only diagnostics for the last application or library build. No worker,
//! dependency resolution or reconstruction from the current files is involved.
use crate::{build::Worked, engine::{out_dir, Engine, Rec, Res}, files, reach::Names, server::Out};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet, HashSet}, fs, path::Path, time::SystemTime};

const FILE: &str = "why.json";

#[derive(Serialize, Deserialize)]
struct Report {
    project: String,
    targets: Vec<String>,
    outside: Vec<String>,
    variant: String,
    finished: u64,
    modules: BTreeMap<String, Vec<Reason>>,
}

#[derive(Serialize, Deserialize)]
struct Reason {
    step: String,
    ran: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lookup_prediction: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fanout: Option<serde_json::Value>,
    why: String,
}

/// Invalidate the previous result under the project lock, before even reading
/// the project. An interrupted, failed or partial build has no usable report.
pub fn begin(root: &Path) -> Res {
    let f = out_dir(root).join(FILE);
    match fs::remove_file(&f) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(files::err(&f)(e)),
        _ => Ok(()),
    }
}

pub fn record(e: &Engine, targets: &[&str], planned: &BTreeSet<String>, ran: &[Worked]) -> Res {
    // A source moved while the compiler ran. There is no consistent build to report.
    if planned.is_empty() { return Ok(()); }
    let mut modules: BTreeMap<_, Vec<Reason>> = planned.iter().map(|m| (m.clone(), vec![])).collect();
    let skipped = e.skipped.lock().unwrap();
    let fanout = e.fanout.lock().unwrap();
    let predictions = e.predictions.lock().unwrap();
    let work = ran.iter().map(|w| (&w.step, true, &w.why));
    for (step, ran, why) in work.chain(skipped.iter().map(|(s, why)| (s, false, why))) {
        let Some((module, _)) = step.split_once(' ') else { continue };
        if let Some(list) = modules.get_mut(module) {
            list.push(Reason { step: step.clone(), ran, fanout: fanout.get(step).cloned(), lookup_prediction: predictions.get(step).cloned(), why: why.clone() });
        }
    }
    let report = Report {
        project: crate::engine::hash([crate::engine::s(&e.p.root)]),
        outside: e.p.modules.iter().filter(|m| !planned.contains(&m.path)).map(|m| m.path.clone()).collect(),
        targets: targets.iter().map(|t| t.to_string()).collect(),
        variant: if e.v.name.is_empty() { "main".into() } else { e.v.name.clone() },
        finished: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs(),
        modules,
    };
    files::write(&out_dir(&e.p.root).join(FILE), &serde_json::to_vec(&report).map_err(|e| e.to_string())?)
}

pub fn run(root: &Path, module: &str, variant: Option<&str>, json: bool, out: &Out) -> Res {
    let f = out_dir(root).join(FILE);
    let bytes = fs::read(&f).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "no completed build report here. Run `tandoor build` successfully first".to_string(),
        _ => files::err(&f)(e),
    })?;
    let report: Report = serde_json::from_slice(&bytes)
        .map_err(|_| "cannot read the last build report. Run `tandoor build` again")?;
    if report.project != crate::engine::hash([crate::engine::s(root)]) {
        return Err("the build report is from a different project directory. Run `tandoor build` here first".into());
    }
    if variant.is_some_and(|v| v != report.variant) {
        return Err(format!("the last build used variant {}. Only that build has a report", report.variant));
    }
    let steps = report.modules.get(module);
    let status = match steps {
        Some(list) if list.iter().any(|s| s.ran) => "ran",
        Some(_) => "skipped",
        None if report.outside.iter().any(|m| m == module) => "not_planned",
        None => return Err(format!("there was no module {module} at the last build")),
    };
    let steps = steps.map_or(&[][..], Vec::as_slice);
    if json {
        let value = serde_json::json!({ "ok": true, "module": module, "targets": report.targets,
            "variant": report.variant, "finished": report.finished, "status": status, "steps": steps });
        out('o', &format!("{value:#}"));
    } else {
        out('o', &format!("{module} in the last build of {} ({})", report.targets.join(", "), report.variant));
        if status == "not_planned" { out('o', "This module was outside the build plan."); }
        if status == "skipped" { out('o', "Skipped. No steps for this module reported work."); }
        for s in steps {
            let verb = if s.ran { "ran" } else { "skipped" };
            out('o', &format!("  {} {verb} — {}", s.step, s.why));
            if let Some(p) = &s.fanout { out('o', &format!("    Kotlin fanout {p}")); }
            if let Some(p) = &s.lookup_prediction { out('o', &format!("    Kotlin lookup prediction {p}")); }
        }
    }
    Ok(())
}

/// Report only what Kotlin actually compared. Folder and snapshot paths may
/// contain private directory names, so show the content IDs alone.
pub fn kotlin(old: &Rec, new: &Rec, names: &Names, changed: &HashSet<u64>) -> String {
    let change = old.saw.iter().zip(&new.saw).find(|((a, x), (b, y))| a == b && x.snap != y.snap);
    let snapshot = |s: &str| Path::new(s).file_stem().and_then(|f| f.to_str())
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|id| id[..12].to_string()).unwrap_or_else(|| "?".into());
    let evidence = match change {
        Some(((step, a), (_, b))) => format!("{step} ABI snapshot {} → {}", snapshot(&a.snap), snapshot(&b.snap)),
        None => match old.saw.iter().zip(&new.saw).find(|((a, x), (b, y))| a == b && x.all != y.all) {
            Some(((step, a), _)) => format!("{step} changed with ABI snapshot {} unchanged", snapshot(&a.snap)),
            None => "dependency inputs changed".into(),
        }
    };
    let lookup = if changed.is_empty() {
        "no changed Kotlin names".into()
    } else if let Some(h) = names.matching(changed) {
        format!("lookup {h:016x} matched one of {} changed names", changed.len())
    } else if names.any(changed) {
        "lookup history incomplete, recompiling conservatively".into()
    } else {
        format!("none of {} changed names were looked up", changed.len())
    };
    format!("{evidence}, {lookup}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Ver;

    #[test]
    fn lookup_evidence_distinguishes_unknown_from_a_real_hit() {
        let rec = |digit: &str| Rec {
            saw: vec![(":dep kotlin".into(), Ver {
                snap: format!("/PRIVATE/{}.snap", digit.repeat(32)),
                ..Default::default()
            })],
            ..Default::default()
        };
        let (old, new) = (rec("a"), rec("b"));
        let mut bytes = vec![0, 1, b'x'];
        bytes.extend(1_i32.to_be_bytes());
        bytes.extend(17_u64.to_be_bytes());
        let names = Names::read(&bytes).unwrap();
        let changed = HashSet::from([17, 29]);
        let hit = kotlin(&old, &new, &names, &changed);
        assert!(hit.contains("0000000000000011") && hit.contains(":dep kotlin ABI snapshot"));
        assert!(!hit.contains("PRIVATE"));
        assert!(kotlin(&old, &new, &Names::unknown(), &changed).contains("history incomplete"));
        assert!(kotlin(&old, &new, &names, &HashSet::from([29])).contains("none of"));
    }
}
