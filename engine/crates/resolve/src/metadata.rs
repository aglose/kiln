//! What a project says about libraries whose published metadata is wrong or incomplete: Gradle's component metadata rules, as plain data.
//!
//! The rules change a component right after it was read, so every graph sees the same one. Alignment is not a property of one component; [`crate::graph`] applies it.
use crate::{model::*, repos::Repo};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct ComponentRule {
    /// A group, group:name or group:name:version, with `*` for anything.
    pub module: String,
    /// Only the variants with these names. Empty: all.
    pub variants: Vec<String>,
    pub add: Vec<Dep>,
    /// A group or group:name, with `*` for anything.
    pub remove: Vec<String>,
    pub capabilities: Vec<Id>,
}

/// The component as the rules leave it, one after the other.
pub fn apply(rules: &[ComponentRule], id: &Id, version: &str, c: Arc<Component>) -> Arc<Component> {
    if !rules.iter().any(|r| Repo::matches(&r.module, id, Some(version))) { return c; }
    let mut c = (*c).clone();
    for r in rules.iter().filter(|r| Repo::matches(&r.module, id, Some(version))) {
        for v in c.variants.iter_mut().filter(|v| r.variants.is_empty() || r.variants.iter().any(|n| **n == *v.name)) {
            // As with Gradle, dependencies and constraints are two lists: only the first is meant here.
            v.deps.retain(|d| d.constraint || !r.remove.iter().any(|p| Repo::matches(p, &(d.group.clone(), d.name.clone()), None)));
            let at = v.deps.iter().position(|d| d.constraint).unwrap_or(v.deps.len());
            v.deps.splice(at..at, r.add.iter().cloned());
            // A variant that names no capability has that of its library. It keeps it.
            if !r.capabilities.is_empty() && v.capabilities.is_empty() { v.capabilities.push(id.clone()); }
            for k in &r.capabilities { if !v.capabilities.contains(k) { v.capabilities.push(k.clone()); } }
        }
    }
    Arc::new(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dep(g: &str, n: &str, constraint: bool) -> Dep { Dep { group: g.into(), name: n.into(), version: Want::of("1"), constraint, ..Default::default() } }
    fn library() -> Arc<Component> {
        let v = |name: &str, deps| Variant { name: name.into(), attributes: vec![], capabilities: vec![], deps, files: Files::Maybe, elsewhere: false, exclude: vec![] };
        Arc::new(Component { variants: vec![v("compile", vec![dep("a", "a", false)]), v("runtime", vec![dep("a", "a", false), dep("b", "b", false), dep("a", "a", true)])], from: 0 })
    }
    fn names(c: &Component, i: usize) -> Vec<String> { c.variants[i].deps.iter().map(|d| format!("{}{}:{}", if d.constraint { "~" } else { "" }, d.group, d.name)).collect() }

    #[test]
    fn rules_change_only_what_they_name() {
        let id: Id = ("g".into(), "lib".into());
        let rule = ComponentRule { module: "g:lib".into(), add: vec![dep("c", "c", false)], remove: vec!["a:a".into()], ..Default::default() };
        let c = library();
        assert!(Arc::ptr_eq(&apply(std::slice::from_ref(&rule), &("g".into(), "other".into()), "1", c.clone()), &c));
        let new = apply(std::slice::from_ref(&rule), &id, "1", c.clone());
        assert_eq!(names(&new, 0), ["c:c"]);
        // The constraint on the removed library stays, and what is added comes before it.
        assert_eq!(names(&new, 1), ["b:b", "c:c", "~a:a"]);
        let one = ComponentRule { variants: vec!["runtime".into()], ..rule.clone() };
        let new = apply(&[one], &id, "1", c.clone());
        assert_eq!(names(&new, 0), ["a:a"]);
        assert_eq!(names(&new, 1), ["b:b", "c:c", "~a:a"]);
        // For one version, for a whole group, and one rule after another.
        let old = ComponentRule { module: "g:lib:2".into(), ..rule.clone() };
        assert!(Arc::ptr_eq(&apply(&[old], &id, "1", c.clone()), &c));
        let undo = ComponentRule { module: "g".into(), remove: vec!["c".into(), "b:*".into()], ..Default::default() };
        assert_eq!(names(&apply(&[rule, undo], &id, "1", c), 1), ["~a:a"]);
    }

    #[test]
    fn an_added_capability_does_not_hide_the_library_itself() {
        let id: Id = ("g".into(), "lib".into()); let other: Id = ("g".into(), "other".into());
        let rule = ComponentRule { module: "*".into(), capabilities: vec![other.clone()], ..Default::default() };
        let c = apply(&[rule.clone(), rule], &id, "1", library());
        assert_eq!(c.variants[0].capabilities, [id, other]);
    }
}
