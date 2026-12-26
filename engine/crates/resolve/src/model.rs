//! What a repository says about a library, reduced to what a class path of an Android or JVM module can need.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub type Text = Arc<str>;
/// `group`, `name`. A module of the project has the group `project` and its path as name.
pub type Id = (Text, Text);
pub const PROJECT: &str = "project";

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Want { pub requires: Text, pub prefers: Text, pub strictly: Text, pub rejects: Vec<Text> }
impl Want { pub fn of(v: &str) -> Want { Want { requires: v.into(), ..Default::default() } } }

/// A file that a dependency asks for by its type or classifier, whatever the library itself offers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Named { pub name: Text, pub extension: Text, pub kind: Text, pub classifier: Option<Text> }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Dep {
    pub group: Text, pub name: Text, pub version: Want,
    /// Says something about a version, but brings nothing in.
    pub constraint: bool, pub endorse: bool, pub force: bool, pub alone: bool,
    pub attributes: Vec<(Text, Text)>, pub capabilities: Vec<Id>,
    /// Group and name; `*` is any.
    pub exclude: Vec<Id>, pub files: Vec<Named>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Files {
    None,
    /// `name-version.extension`; if there is none, `name-version.jar`.
    Packaging(Text), /// A jar that need not exist.
    Maybe, /// Local name, address relative to the folder of the version, checksum.
    Listed(Vec<(Text, Text, Option<Text>)>),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant { pub name: Text, pub attributes: Vec<(Text, Text)>, pub capabilities: Vec<Id>, pub deps: Vec<Dep>, pub files: Files, /// Only points to another library.
    pub elsewhere: bool, /// What this variant never lets in: for modules of the project.
    pub exclude: Vec<Id> }
impl Variant { pub fn get(&self, a: &str) -> Option<&Text> { self.attributes.iter().find(|x| &*x.0 == a).map(|x| &x.1) } }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Component { pub variants: Vec<Variant>, /// The repository it came from, as a number.
    pub from: usize }

pub const CATEGORY: &str = "org.gradle.category";
pub const USAGE: &str = "org.gradle.usage";
pub const ELEMENTS: &str = "org.gradle.libraryelements";
pub const BUNDLING: &str = "org.gradle.dependency.bundling";
pub const ENVIRONMENT: &str = "org.gradle.jvm.environment";
pub const JVM: &str = "org.gradle.jvm.version";
pub const NATIVE_TARGET: &str = "org.jetbrains.kotlin.native.target";
pub const PLATFORM: &str = "org.jetbrains.kotlin.platform.type";
pub const BUILD_TYPE: &str = "com.android.build.api.attributes.BuildTypeAttr";
pub const FLAVOR: &str = "com.android.build.api.attributes.ProductFlavor:";
