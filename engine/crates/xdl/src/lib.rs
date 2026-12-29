//! The build file: reading, checking, combining and editing `tandoor.xdl`.

pub mod catalog;
pub mod compare;
pub mod convert;
pub mod diag;
pub mod edit;
pub mod eval;
pub mod format;
pub mod outside;
pub mod paparazzi;
pub mod project;
mod relations;
pub mod schema;
pub mod show;
pub mod sqldelight;
pub mod syntax;

pub use project::{load, Project};

#[cfg(test)]
mod tests {
    #[test]
    fn the_schema_reads_and_documents_everything() {
        let s = crate::schema::Schema::tandoor();
        for x in &s.scopes {
            for p in &x.props {
                assert!(!p.doc.is_empty(), "{}.{} has no documentation", x.name, p.name);
            }
            for e in &x.exts {
                assert!(x.props.iter().all(|p| p.name != s.scopes[*e].block));
            }
        }
        assert_eq!(s.roots().map(|r| &*r.block).collect::<Vec<_>>(), ["project", "androidApplication", "dynamicFeature", "assetPack", "androidLibrary", "androidTest", "jvmLibrary", "kmpLibrary"]);
    }
}
