//! Run SQLDelight with its own Kotlin and IntelliJ dependencies, isolated
//! from the Kotlin compiler worker. The launcher needs no Gradle runtime.
use crate::{engine::{hash, s, Engine, Res}, files::{err, list, put, remove}};
use tandoor_xdl::project::Module;
use std::{env, fs, process::Command};

const LAUNCHER: &str = include_str!("SqlDelight.java");

impl Engine {
    pub fn sql_delight(&self, m: &Module) -> Res {
        let Some(db) = &m.features.sql_delight else { return Ok(()) };
        let step = format!("{} sqldelight", m.path);
        let out = self.at(&m.path).join("generated/sqldelight");
        let roots = self.folders(m, "sqldelight");
        let variant = self.variant(m).name;
        let project = m.path.rsplit(':').next().filter(|x| !x.is_empty()).unwrap_or(&self.p.name);
        let mut key = vec![hash([LAUNCHER]), self.tool_sum("sqldelight"), s(&self.java),
            format!("{db:?}"), variant.clone(), project.to_string()];
        let mut any = false;
        for root in &roots {
            key.push(s(root));
            for file in list(root, &|name| name.ends_with(".sq") || name.ends_with(".sqm")) {
                any = true;
                key.extend([s(&file), self.hashes.of(&file)?.to_hex().to_string()]);
            }
        }
        if !any {
            if out.exists() { self.forget(&step)?; remove(&out)?; }
            return Ok(());
        }
        let contents = || -> Res<Vec<String>> {
            Ok(self.hashes.tree(&out)?.into_iter().map(|(f, h)| format!("{h} {f}")).collect())
        };
        if let Some(old) = self.rec(&step) {
            if old.gives != contents()? { self.forget(&step)?; }
        }
        self.keyed(&step, hash(key), &[&out], || {
            let launcher = self.at(&m.path).join("SqlDelight.java");
            put(&launcher, LAUNCHER.as_bytes())?;
            let cp = env::join_paths(self.tool("sqldelight")?).map_err(|e| e.to_string())?;
            remove(&out)?;
            fs::create_dir_all(&out).map_err(err(&out))?;
            let result = Command::new(self.java.join("bin/java"))
                .arg("-cp").arg(cp).arg(launcher)
                .arg(&db.package_name).arg(&db.database).arg(&variant).arg(&out)
                .arg(db.verify_migrations.to_string()).arg(project).args(&roots)
                .output().map_err(|e| format!("cannot run SQLDelight: {e}"))?;
            if !result.status.success() {
                return Err(format!("{}: SQLDelight failed: {}", m.path, String::from_utf8_lossy(&result.stderr).trim()));
            }
            contents()
        })?;
        Ok(())
    }
}
