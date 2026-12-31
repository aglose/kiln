//! From the folder of a project to its modules, fully evaluated: [`load`].
//!
//! [`Sources`] holds the texts, [`Evaluated`] the values in effect with their origins, and [`Project`] the plain
//! structs that the engine builds from.

use crate::catalog::{self, Catalog, Library};
use crate::diag::{mean, Diag};
use crate::eval::{check, check_block, By, Item, Merge, Origin, Rec, Rules, Val};
use crate::outside::{plain, Given, Outside, Source, SourceKind};
use crate::schema::Schema;
use crate::syntax::{parse, Document, Kind, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The name of a build file.
pub const FILE: &str = "tandoor.xdl";

/// The whole project, evaluated.
#[derive(Debug, Default)]
pub struct Project {
    pub root: PathBuf,
    pub name: String,
    pub repositories: Vec<Repository>,
    /// Libraries whose version counts whatever anything else asks for.
    pub force: Vec<Library>,
    /// Group and name, and what is taken in its place wherever it is asked for: a library with a version, or a module.
    pub replace: Vec<((String, String), On)>,
    /// What libraries should have said about themselves, in order.
    pub metadata_rules: Vec<MetadataRule>,
    pub default_variant: Option<String>,
    pub kotlin_version: String,
    pub ksp_version: Option<String>,
    pub android_plugin: AndroidPlugin,
    pub android_builder: Option<String>,
    pub android_build_tools: Option<String>,
    /// Sorted by path.
    pub modules: Vec<Module>,
    /// Publishing coordinates per module path (`publishing { group; artifact; version }`).
    pub publishing: std::collections::BTreeMap<String, Publishing>,
    /// Looks up the values that come from outside.
    pub outside: Outside,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Repository {
    pub at: Address,
    pub module_directory: Option<String>,
    /// Group, group:name or group:name:version, with `*` for anything. Empty: everything.
    pub only: Vec<String>,
    pub except: Vec<String>,
    pub exclusive: bool,
    pub access: Option<Access>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Address {
    #[default]
    Google,
    MavenCentral,
    GradlePluginPortal,
    Url(String),
}

/// Group, group:name or group:name:version, with `*` for anything, and what changes for the libraries it fits.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MetadataRule {
    pub module: String,
    /// Empty: all.
    pub variants: Vec<String>,
    pub add: Vec<Library>,
    /// `group` or `group:name`.
    pub remove: Vec<String>,
    pub capabilities: Vec<(String, String)>,
    /// All libraries of the rules with this name have one version.
    pub align: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Access {
    Login { user: Given<String>, password: Given<String> },
    /// The header and what goes before the token.
    Token { header: String, before: &'static str, token: Given<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleKind {
    AndroidApplication,
    AndroidLibrary,
    AndroidTest,
    JvmLibrary,
}

#[derive(Clone, Debug)]
pub struct Module {
    pub steps: Vec<BuildStep>,
    pub replace: Vec<((String, String), On)>,
    /// `:core:data`.
    pub path: String,
    /// `core/data`, relative to the project's root.
    pub dir: String,
    /// The build file, relative to the project's root.
    pub file: String,
    pub kind: ModuleKind,
    /// These are the tests of this module and not a module with a file; see `Module::unit_tests`.
    pub tests: Option<String>,
    /// These are the test fixtures (`src/testFixtures`) of this module; see `Module::test_fixtures`.
    pub fixtures_of: Option<String>,
    /// The preset it starts from.
    pub preset: Option<String>,
    /// The Java version of the sources and the class files.
    pub java: i64,
    pub kotlin: Kotlin,
    /// For the code generators.
    pub processor_options: Vec<(String, String)>,
    /// Everything in effect: written here, from defaults and presets, and from the features.
    pub dependencies: Vec<Dependency>,
    /// By the name of the source set.
    pub sources: Vec<(String, Folders)>,
    pub testing: Testing,
    pub lint: Lint,
    pub android: Option<Android>,
    pub features: Features,
}

#[derive(Clone, Debug)]
pub struct BuildStep {
    pub cache: bool,
    pub name: String,
    pub tool: String,
    pub sha256: String,
    pub attach: String,
    pub inputs: Vec<String>,
    pub args: Vec<String>,
    pub outputs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Publishing {
    pub group: Option<String>,
    pub artifact: Option<String>,
    pub version: Option<String>,
}

/// Folders with sources outside `src`, relative to the module, as pairs of the kind and the folder.
pub type Folders = Vec<(&'static str, String)>;

#[derive(Clone, Debug, PartialEq)]
pub struct NativeCode {
    pub cmake: String,
    /// The makefile, if `ndk-build` is used and not CMake.
    pub ndk_build: Option<String>,
    pub ndk: String,
    pub cmake_version: String,
    pub abis: Vec<String>,
    pub arguments: Vec<String>,
    pub c_flags: Vec<String>,
    pub cpp_flags: Vec<String>,
    pub targets: Vec<String>,
}

/// A C or C++ library in the Prefab package that a library publishes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefabModule {
    /// Also the name of the target that builds it.
    pub name: String,
    /// A folder, from that of the module.
    pub headers: Option<String>,
    pub library_name: Option<String>,
    pub header_only: bool,
    pub export_libraries: Vec<String>,
}

/// One physical compilation of a logical KMP project. Android has the public
/// path when present, then JVM, then the first native target.
#[derive(Clone, Debug)]
pub struct Kmp {
    pub project: String,
    pub target: &'static str,
    /// Gradle target name (e.g. "desktop" for `jvm("desktop")`, otherwise same as `target`).
    pub target_name: String,
    pub konan: Option<&'static str>,
    pub framework: Option<(String, bool)>,
    /// Modules or libraries exported into an Apple framework's public API.
    pub framework_exports: Vec<On>,
    /// Use AGP 9's `androidHostTest` source set instead of `androidUnitTest`.
    pub host_test: bool,
    /// Enable AGP 9's `androidDeviceTest` source set.
    pub device_test: bool,
    /// AGP device tests inherit commonTest independently from host tests.
    pub device_hierarchy: Option<KmpHierarchy>,
    /// Extra KMP library modules whose test KLIBs are linked into a combined simulator test binary.
    pub test_modules: Vec<String>,
    /// Named filtered test suites executed against the combined test binary.
    pub test_suites: BTreeMap<String, NativeTestSuite>,
    hierarchy: [KmpHierarchy; 2],
}

/// Filtered test suite executed against a native test binary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeTestSuite {
    pub include_tests: Vec<String>,
    pub exclude_tests: Vec<String>,
}

/// The graph is scoped to one compilation. Siblings may share ancestors,
/// but neither can see the other's declarations until a child joins them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KmpHierarchy {
    pub sets: Vec<String>,
    pub edges: Vec<String>,
}

impl Kmp {
    pub fn sets(&self, test: bool) -> Vec<String> {
        self.hierarchy[test as usize].sets.clone()
    }

    pub fn refines(&self, test: bool) -> Vec<String> {
        self.hierarchy[test as usize].edges.clone()
    }

    /// Defaults apply to a source set only when dependsOn is omitted.
    pub fn standard(target: &str, test: bool) -> Vec<String> {
        Self::standard_for(target, target, false, test)
    }

    /// Defaults for a target with an optional custom name (e.g. `jvm("desktop")`) or AGP 9 `androidHostTest`.
    pub fn standard_for(target: &str, target_name: &str, host_test: bool, test: bool) -> Vec<String> {
        let mut names = vec!["common".to_string()];
        if !matches!(target, "jvm" | "android") {
            names.push("native".into());
            if target != "linuxX64" { names.push("apple".into()); }
            if target.starts_with("ios") { names.push("ios".into()); }
            if target.starts_with("macos") { names.push("macos".into()); }
        }
        names.push(target_name.to_string());
        names.into_iter().map(|n| {
            let suffix = match (test, target, n.as_str()) {
                (true, "android", "android") if host_test => "HostTest",
                (true, "android", "android") => "UnitTest",
                (true, _, _) => "Test",
                (false, _, _) => "Main",
            };
            format!("{n}{suffix}")
        }).collect()
    }

    pub fn standard_set(name: &str) -> bool {
        let schema = Schema::tandoor();
        schema.scopes[schema.scope("KmpSets").unwrap()].props.iter().any(|p| &*p.name == name)
    }

    pub fn resolve(target: &str, test: bool, overrides: &BTreeMap<String, Vec<String>>) -> Result<KmpHierarchy, String> {
        Self::resolve_for(target, target, false, test, overrides)
    }

    pub fn resolve_for(target: &str, target_name: &str, host_test: bool, test: bool, overrides: &BTreeMap<String, Vec<String>>) -> Result<KmpHierarchy, String> {
        Self::resolve_graph(target, test, Self::standard_for(target, target_name, host_test, test), overrides)
    }

    pub fn resolve_device(overrides: &BTreeMap<String, Vec<String>>) -> Result<KmpHierarchy, String> {
        Self::resolve_graph("android", true, vec!["commonTest".into(), "androidDeviceTest".into()], overrides)
    }

    /// Switch only the synthetic instrumentation module to the device graph.
    pub fn use_device_test_hierarchy(&mut self) {
        if let Some(graph) = &self.device_hierarchy { self.hierarchy[1].clone_from(graph); }
    }

    fn resolve_graph(target: &str, test: bool, defaults: Vec<String>, overrides: &BTreeMap<String, Vec<String>>) -> Result<KmpHierarchy, String> {
        let common = &defaults[0];
        let mut graph = KmpHierarchy::default();
        let mut path = std::collections::BTreeSet::new();
        let mut pending = vec![(defaults.last().unwrap(), false)];
        while let Some((name, visited)) = pending.pop() {
            if visited {
                path.remove(name);
                graph.sets.push(name.clone());
                continue;
            }
            if graph.sets.contains(name) { continue; }
            if !path.insert(name) { return Err(format!("cycle in KMP dependsOn at {name}")); }
            if !name.ends_with(if test { "Test" } else { "Main" }) {
                return Err(format!("KMP source set {name} has the wrong source scope for {target}"));
            }
            let pos = defaults.iter().position(|s| s == name);
            if pos.is_none() && Self::standard_set(name) {
                return Err(format!("KMP source set {name} is unavailable for {target}"));
            }
            let parents = match overrides.get(name) {
                Some(parents) => parents.as_slice(),
                None => match pos {
                    Some(0) => &[],
                    Some(i) => &defaults[i-1..i],
                    None => return Err(format!("unknown KMP source set {name}")),
                },
            };
            if parents.is_empty() != (name == common) {
                return Err(format!("only {common} may have no parents in {target}"));
            }
            pending.push((name, true));
            for parent in parents.iter().rev() {
                let edge = format!("{name}:{parent}");
                if graph.edges.contains(&edge) { return Err(format!("duplicate KMP dependsOn edge {edge}")); }
                graph.edges.push(edge);
                pending.push((parent, false));
            }
        }
        graph.edges.sort();
        Ok(graph)
    }
}

impl Module {
    pub fn project_path(&self) -> &str { self.kotlin.kmp.as_ref().map_or(&self.path, |k| &k.project) }
    pub fn konan(&self) -> Option<&'static str> { self.kotlin.kmp.as_ref()?.konan }
}

#[derive(Clone, Debug, Default)]
pub struct Kotlin {
    pub kmp: Option<Kmp>,
    pub kapt: Option<Kapt>,
    pub module_name: Option<String>,
    pub opt_in: Vec<String>,
    pub arguments: Vec<String>,
    pub warnings_as_errors: Option<Given<bool>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kapt {
    pub arguments: BTreeMap<String, String>,
    pub javac_options: BTreeMap<String, String>,
    pub correct_error_types: bool,
    pub use_build_cache: bool,
}

impl Default for Kapt {
    fn default() -> Self { Self { arguments: BTreeMap::new(), javac_options: BTreeMap::new(), correct_error_types: false, use_build_cache: true } }
}

#[derive(Clone, Debug, Default)]
pub struct Lint {
    pub baseline: Option<String>,
    pub lint_config: Option<String>,
    pub check_release_builds: bool,
    pub warnings_as_errors: bool,
    pub allow_errors: bool,
    pub check_all_warnings: bool,
    pub ignore_warnings: bool,
    pub xml_report: bool,
    pub sarif_report: bool,
    pub check_dependencies: bool,
    pub ignore_test_sources: bool,
    pub disable: Vec<String>,
    pub enable: Vec<String>,
    pub check_only: Vec<String>,
    pub fatal: Vec<String>,
    pub error: Vec<String>,
    pub warning: Vec<String>,
    pub informational: Vec<String>,
    pub checks: Vec<On>,
    /// The module whose checks go into this library.
    pub publish: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fixtures {
    pub enabled: bool,
    pub android_resources: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Testing {
    pub kotlin_test_without_framework: bool,
    pub separate_ksp: bool,
    pub separate_kapt: bool,
    pub jvm_environments: Vec<(String, String)>,
    pub include_classes: Vec<String>,
    pub exclude_classes: Vec<String>,
    pub include_tests: Vec<String>,
    pub exclude_tests: Vec<String>,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub include_categories: Vec<String>,
    pub exclude_categories: Vec<String>,
    pub junit_platform: bool,
    pub fork_every: usize,
    /// Processes that may run test classes of this module side by side.
    pub parallel_forks: usize,
    pub target_sdk: Option<i64>,
    pub include_android_resources: bool,
    pub return_default_values: bool,
    pub heap: Option<String>,
    pub jvm_arguments: Vec<String>,
    pub system_properties: Vec<(String, String)>,
    pub runner: Option<String>,
    pub test_id: Option<String>,
    pub test_namespace: Option<String>,
    pub runner_arguments: Vec<Placeholder>,
    pub animations_disabled: bool,
    /// Select AndroidX Test Orchestrator for application instrumentation.
    pub orchestrator: bool,
    pub managed_devices: Vec<ManagedDevice>,
    pub helpers: Vec<On>,
    pub fixtures: Option<Fixtures>,
}

#[derive(Debug, Clone)]
pub struct ManagedDevice {
    pub name: String,
    pub device: String,
    pub api_level: i64,
    pub image: String,
}

#[derive(Clone, Debug, Default)]
pub struct Android {
    pub android_resources: bool,
    pub namespace: String,
    pub compile_sdk: i64,
    pub compile_sdk_minor: Option<i64>,
    pub min_sdk: i64,
    pub target_sdk: Option<i64>,
    pub desugaring: Option<Library>,
    pub placeholders: Vec<Placeholder>,
    pub res_values: Vec<Placeholder>,
    pub generated_assets: Vec<(String, AssetCopy)>,
    /// None: no class `BuildConfig`.
    pub build_config: Option<Vec<Constant>>,
    /// In the order of the file; the first of a dimension is what a command picks when it does not say.
    pub flavors: Vec<Flavor>,
    /// `debug` and `release` first, then others.
    pub build_types: Vec<BuildType>,
    /// Per dimension this module has not, the flavors to take from others.
    pub missing_dimensions: Vec<(String, Vec<String>)>,
    pub packaging: Packaging,
    pub splits: Splits,
    pub signing: Vec<SigningKey>,
    pub debug_keystore: Option<String>,
    pub licensee_asset: Option<String>,
    pub about_libraries_resource: Option<String>,
    pub bundle: Bundle,
    // Of an app.
    pub keep_rules: Vec<KeepRules>,
    pub application_id: Option<String>,
    pub version_code: Option<Given<i64>>,
    pub version_name: Option<Given<String>>,
    // Of a library.
    pub resource_prefix: Option<String>,
    /// Of an application: its `dynamicFeature` modules in the order of the file, which gives their resources their numbers.
    pub dynamic_features: Vec<String>,
    /// Of an application: its `assetPack` modules.
    pub asset_packs: Vec<String>,
    /// This is a `dynamicFeature`: put together like a library, and delivered in the bundle of the app that lists it.
    pub is_feature: bool,
    pub consumer_keep_rules: Vec<String>,
    /// What the AAR offers to native code elsewhere, by the name of the target.
    pub prefab_publishing: Vec<PrefabModule>,
    // Of a test module.
    pub tested_app: Option<String>,
    pub self_instrumenting: bool,
}

/// What stands in a manifest for `${name}`.
pub type Placeholder = (String, Given<String>);

/// Deterministic files or folders copied into `assets/` before packaging.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssetCopy {
    pub from: Vec<Given<String>>,
    pub from_list: Option<Given<String>>,
    pub source_dir: Option<String>,
    pub from_property: Option<String>,
    pub into: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub flatten: bool,
}

#[derive(Debug, Clone)]
pub struct Constant {
    pub name: String,
    /// As Java writes it: `String`, `int`, `boolean`, or what the file says.
    pub java_type: String,
    pub value: ConstantValue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConstantValue {
    /// Text without its quotes, a number or a boolean.
    Plain(Given<String>),
    /// An expression in Java.
    Java(String),
    Git(GitField),
    /// Ordered basenames from a generatedAssets rule with sourceDir.
    AssetNames(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GitField {
    Branch,
    Revision(Option<u8>),
}

#[derive(Clone, Debug, Default)]
pub struct Flavor {
    pub abi_filters: Vec<String>,
    pub test_id: Option<String>,
    pub test_runner: Option<String>,
    pub runner_arguments: Vec<Placeholder>,
    pub application_id: Option<String>,
    pub version_code: Option<Given<i64>>,
    pub version_name: Option<Given<String>>,
    pub target_sdk: Option<i64>,
    pub signing: Option<String>,
    pub keep_rules: Vec<KeepRules>,
    pub consumer_keep_rules: Vec<String>,
    pub name: String,
    pub dimension: String,
    pub application_id_suffix: Option<String>,
    pub version_name_suffix: Option<String>,
    pub min_sdk: Option<i64>,
    pub build_config: Vec<Constant>,
    pub placeholders: Vec<Placeholder>,
    pub res_values: Vec<Placeholder>,
    pub generated_assets: Vec<(String, AssetCopy)>,
}

#[derive(Debug, Default, Clone)]
pub struct BuildType {
    /// Have aapt2 generate pseudo-localized strings for this build type.
    pub pseudo_locales_enabled: bool,
    pub abi_filters: Vec<String>,
    pub debug_symbol_level: Option<String>,
    pub consumer_keep_rules: Vec<String>,
    pub name: String,
    pub debuggable: bool,
    /// An explicit false can override a profileable build type inherited with `like`.
    pub profileable: Option<bool>,
    pub minify: Option<Given<bool>>,
    pub shrink_resources: Option<Given<bool>>,
    pub keep_rules: Vec<KeepRules>,
    pub application_id_suffix: Option<String>,
    pub version_name_suffix: Option<String>,
    /// A name in `Android::signing`, or `debug`.
    pub signing: Option<String>,
    pub unsigned: bool,
    pub build_config: Vec<Constant>,
    pub placeholders: Vec<Placeholder>,
    pub res_values: Vec<Placeholder>,
    pub generated_assets: Vec<(String, AssetCopy)>,
    pub fallbacks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeepRules {
    /// Relative to the module's folder.
    File(String),
    /// Of the Android SDK: `proguard-android.txt` or `proguard-android-optimize.txt`.
    Sdk(&'static str),
}

#[derive(Clone, Debug)]
pub struct SigningKey {
    pub name: String,
    pub store_file: Given<String>,
    pub store_password: Given<String>,
    pub key_alias: Given<String>,
    pub key_password: Given<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Packaging {
    pub no_compress: Vec<String>,
    pub locales: Vec<String>,
    pub generate_locale_config: bool,
    pub default_locale: Option<String>,
    pub abi_filters: Vec<String>,
    pub resource_excludes: Vec<String>,
    pub resource_pick_first: Vec<String>,
    pub resource_merge: Vec<String>,
    pub native_excludes: Vec<String>,
    pub native_pick_first: Vec<String>,
    pub ndk: Option<String>,
    pub keep_debug_symbols: Vec<String>,
    pub compress_native: bool,
    /// Not said: compressed if the app runs on Android 8.1 or older.
    pub compress_dex: Option<bool>,
}

/// Default ABI split targets in AGP when `splits.abi.include` is omitted.
pub const DEFAULT_SPLIT_ABIS: [&str; 4] = ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"];
/// All Android ABI tags accepted by AGP's `AbiSplitOptions`.
pub const ALLOWED_SPLIT_ABIS: [&str; 8] = ["arm64-v8a", "armeabi", "armeabi-v7a", "mips", "mips64", "riscv64", "x86", "x86_64"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Splits {
    pub abi: AbiSplits,
    /// APKs selected by resource density.
    pub density: DensitySplits,
}

/// The six densities enabled by default in Android's density splits DSL.
pub const DEFAULT_DENSITIES: [&str; 6] = ["ldpi", "mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DensitySplits {
    /// Enable density splits.
    pub enable: bool,
    /// Requested densities before exclusions.
    pub include: Vec<String>,
    /// Densities to omit.
    pub exclude: Vec<String>,
    /// Manifest-compatible screen sizes, in declaration order.
    pub compatible_screens: Vec<String>,
    /// Also keep an APK with every density.
    pub universal_apk: bool,
    /// Additions to the base version code.
    pub version_code_offsets: std::collections::BTreeMap<String, i32>,
    /// Per-density replacements for the base version name.
    pub version_names: std::collections::BTreeMap<String, String>,
}

impl DensitySplits {
    pub fn densities(&self) -> Vec<String> {
        if !self.enable { return vec![]; }
        let mut out = if self.include.is_empty() { DEFAULT_DENSITIES.map(String::from).to_vec() } else { self.include.clone() };
        out.retain(|d| !self.exclude.contains(d));
        out.sort();
        out.dedup();
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbiSplits {
    pub enable: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub universal_apk: bool,
    pub version_code_offsets: std::collections::BTreeMap<String, i32>,
    /// Per-ABI replacements for the base version name.
    pub version_names: std::collections::BTreeMap<String, String>,
}

impl AbiSplits {
    /// A universal APK may limit its native libraries to the same ABIs as its splits.
    pub fn accepts_filters(&self, filters: &[String]) -> bool {
        if filters.is_empty() { return true; }
        if !self.universal_apk { return false; }
        let mut filters = filters.to_vec();
        filters.sort();
        filters.dedup();
        filters == self.abis()
    }

    /// Resolved, sorted, deduplicated list of ABIs to build per-ABI APKs for.
    /// Empty when ABI splits are disabled.
    pub fn abis(&self) -> Vec<String> {
        if !self.enable {
            return vec![];
        }
        let base: Vec<String> = if self.include.is_empty() {
            DEFAULT_SPLIT_ABIS.iter().map(|s| (*s).to_string()).collect()
        } else {
            self.include.clone()
        };
        let mut out: Vec<String> = base.into_iter().filter(|a| !self.exclude.contains(a)).collect();
        out.sort();
        out.dedup();
        out
    }
}

/// `None`: what is usual.
#[derive(Clone, Debug, Default)]
pub struct Bundle {
    pub split_abi: Option<bool>,
    pub split_density: Option<bool>,
    pub split_language: Option<bool>,
    pub archive: Option<bool>,
    pub libraries: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposeResources {
    pub package: String,
    pub class_name: String,
    pub public: bool,
    pub source_directory: Option<String>,
}

impl ComposeResources {
    /// Keep source paths portable between the Gradle import and native builds.
    pub fn valid_source_directory(path: &str) -> bool {
        !path.starts_with('~') && !path.contains([':', '\\']) && !path.chars().any(char::is_control)
            && path.split('/').all(|part| {
                !part.is_empty() && part.trim() == part && !part.ends_with('.')
                    && !["build", "generated", ".gradle", ".git", ".tandoor"].iter()
                        .any(|reserved| part.eq_ignore_ascii_case(reserved))
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoogleServices {
    /// The build types that may do without the file or a client in it. Not inherited with `like`: a new one needs both.
    pub optional_in: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Features {
    pub compose_resources: Option<ComposeResources>,
    pub compose: Option<Compose>,
    pub hilt: Option<Hilt>,
    pub room: Option<Room>,
    pub kotlin_serialization: bool,
    pub parcelize: bool,
    /// The version of its library.
    pub view_binding: Option<String>,
    pub data_binding: Option<DataBinding>,
    pub aidl: bool,
    pub metro: Option<Metro>,
    pub compiler_plugins: Vec<CompilerPlugin>,
    pub strict_deps: bool,
    pub ksp_declaration_providers: std::collections::BTreeSet<String>,
    pub native_code: Option<NativeCode>,
    /// Native code may use the C and C++ libraries in AARs.
    pub prefab: bool,
    pub protobuf: Option<Protobuf>,
    pub sql_delight: Option<SqlDelight>,
    pub google_services: Option<GoogleServices>,
    pub firebase_performance: bool,
    pub crashlytics: Option<Crashlytics>,
    pub oss_licenses: bool,
    pub baseline_profile: Option<BaselineProfile>,
    pub coverage: Option<Coverage>,
    pub roborazzi: bool,
    /// Host tests render with Paparazzi, see [`crate::paparazzi`].
    pub paparazzi: bool,
    pub ktlint: Option<Ktlint>,
    pub detekt: Option<Detekt>,
    /// The module is an `assetPack`: it has assets and nothing to compile.
    pub asset_pack: Option<AssetPack>,
    /// Compose Desktop / JVM desktop application settings.
    pub desktop_application: Option<DesktopApplication>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopApplication {
    pub main_class: String,
    pub jvm_args: Vec<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub description: Option<String>,
    pub vendor: Option<String>,
    pub modules: Vec<String>,
    pub app_resources_root_dir: Option<String>,
    pub mac_os: Option<DesktopMacOs>,
    pub linux: Option<DesktopPlatform>,
    pub windows: Option<DesktopPlatform>,
    pub native_helpers: Vec<NativeHelper>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopMacOs {
    pub bundle_id: Option<String>,
    pub dock_name: Option<String>,
    pub app_category: Option<String>,
    pub minimum_system_version: Option<String>,
    pub icon_file: Option<String>,
    pub info_plist_extra_xml: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopPlatform {
    pub icon_file: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeHelper {
    pub source: String,
    pub output: String,
    pub kind: String,
    pub module_name: Option<String>,
    pub target_os: String,
    pub min_os_version: Option<String>,
    pub optimize: bool,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompilerPlugin {
    pub tests_only: bool,
    pub id: String,
    pub dep: Option<Library>,
    pub jar: Option<String>,
    /// Ordered and repeatable, as for Kotlin's -P.
    pub options: Vec<String>,
    /// Names of options that get a folder. `None`: nobody has said what the plugin writes besides classes.
    pub outputs: Option<Vec<String>>,
}
impl CompilerPlugin {
    /// Every option of the plugin and the folders among them, with those below `at`.
    pub fn told(&self, at: &Path) -> (Vec<String>, Vec<PathBuf>) {
        let folders: Vec<_> = self.outputs.iter().flatten().map(|o| (o, at.join(&self.id).join(o))).collect();
        let options = self.options.iter().cloned().chain(folders.iter().map(|(o, d)| format!("{o}={}", d.display()))).collect();
        (options, folders.into_iter().map(|f| f.1).collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetPack {
    pub name: String,
    /// `install-time`, `fast-follow` or `on-demand`.
    pub delivery: String,
}

/// Which files of a module a tool for its sources reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chosen {
    /// Folders relative to the module's. None: those that are usual for the tool.
    pub sources: Option<Vec<String>>,
    /// Relative to each source folder. Empty: all.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ktlint {
    pub version: String,
    pub rule_sets: Vec<Library>,
    /// Relative to the project's root.
    pub editor_config: Option<String>,
    /// Relative to the module's folder.
    pub baseline: Option<String>,
    pub scripts: bool,
    pub files: Chosen,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detekt {
    pub version: String,
    pub plugins: Vec<Library>,
    /// Analyze with the class path that the module compiles with.
    pub type_resolution: bool,
    /// More to analyze against, before the module's own class path. Resolved separately from the app.
    pub classpath: Vec<Library>,
    /// Lets detekt write to the sources when a command asks for corrections.
    pub auto_correct: bool,
    /// Relative to the project's root.
    pub config: Vec<String>,
    /// Relative to the module's folder.
    pub baseline: Option<String>,
    pub build_upon_default: bool,
    pub all_rules: bool,
    pub disable_defaults: bool,
    pub files: Chosen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlDelight {
    pub database: String,
    pub package_name: String,
    pub verify_migrations: bool,
}

/// Only versions with a matching set of tools and pinned AAPT2 binaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AndroidPlugin { #[default] V9_3_2, V9_3_3, V9_5_3, V9_6_0Alpha08 }
impl AndroidPlugin {
    pub fn parse(version: &str) -> Option<Self> {
        [Self::V9_3_2, Self::V9_3_3, Self::V9_5_3, Self::V9_6_0Alpha08].into_iter().find(|p| p.version() == version)
    }
    pub const fn version(self) -> &'static str {
        match self { Self::V9_3_2 => "9.3.2", Self::V9_3_3 => "9.3.3", Self::V9_5_3 => "9.5.3", Self::V9_6_0Alpha08 => "9.6.0-alpha08" }
    }
}
pub const ANDROID_PLUGIN: &str = AndroidPlugin::V9_3_2.version();

#[derive(Clone, Debug)]
pub struct Compose {
    /// Relative to the project's root.
    pub stability_files: Vec<String>,
    pub metrics: Given<bool>,
    pub reports: Given<bool>,
}

/// Android's plugin adds its libraries and its annotation processor.
#[derive(Clone, Debug, PartialEq)]
pub struct DataBinding {
    pub version: String,
    pub default_adapters: bool,
    pub ktx: bool,
}

#[derive(Clone, Debug)]
pub struct Hilt {
    pub aggregate: bool,
}

/// Its plugin for Gradle adds the library to every variant by the name of the variant, which decides the order of a class path.
#[derive(Clone, Debug, PartialEq)]
pub struct Metro {
    pub version: String,
    pub options: Vec<(String, String)>,
}

impl Metro {
    pub const PLUGIN: &'static str = "dev.zacsweers.metro.compiler";
    /// What Metro's own plugin for Gradle tells the compiler when a script says nothing, where it is not what the compiler does anyway.
    const SAID: [(&'static str, &'static str); 4] = [("enabled", "true"), ("generate-classes-in-ir", "true"), ("enable-private-provider-properties", "true"), ("plugin-order-set", "true")];
    /// The options for the compiler.
    pub fn told(&self) -> impl Iterator<Item = (&str, &str)> {
        let own = self.options.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        Metro::SAID.into_iter().filter(|s| !self.options.iter().any(|o| o.0 == s.0)).chain(own)
    }
    /// It comes before the plugins that use what it makes.
    pub fn order() -> [String; 2] {
        ["androidx.compose.compiler.plugins.kotlin", "org.jetbrains.kotlinx.serialization"].map(|p| format!("-Xcompiler-plugin-order={}>{p}", Metro::PLUGIN))
    }
    /// Whether an option only says what goes without saying.
    pub fn usual(name: &str, value: &str) -> bool {
        const ALSO: &str = "max-ir-errors-count=20 debug=false generate-assisted-factories=false generate-contribution-hints=true statements-per-init-fun=25 enable-graph-sharding=true keys-per-graph-shard=2000 enable-switching-providers=false optional-binding-behavior=DEFAULT diagnostics-render-mode=PLAIN public-scoped-provider-severity=NONE non-public-contribution-severity=NONE warn-on-inject-annotation-placement=true interop-annotations-named-arg-severity=NONE unused-graph-inputs-severity=WARN derived-binding-overlap-severity=NONE enable-top-level-function-injection=false contributes-as-inject=true enable-klib-params-check=false patch-klib-params=true force-enable-fir-in-ide=false compiler-version= compiler-version-aliases= enable-function-providers=true enable-suspend-providers=false enable-derived-bindings=false desugared-provider-severity=WARN generate-contribution-providers=false enable-circuit-codegen=false enable-runtime-tracing=false enable-dagger-runtime-interop=false enable-kclass-to-class-interop=false interop-include-javax-annotations=false interop-include-jakarta-annotations=false interop-include-dagger-annotations=false interop-include-kotlin-inject-annotations=false interop-include-anvil-annotations=false interop-include-kotlin-inject-anvil-annotations=false enable-dagger-anvil-interop=false interop-include-guice-annotations=false enable-guice-runtime-interop=false interop-include-hilt-annotations=false";
        Metro::SAID.contains(&(name, value)) || ALSO.split(' ').any(|o| o.split_once('=') == Some((name, value)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    /// Relative to the module's folder.
    pub schema_directory: Option<String>,
    pub generate_kotlin: bool,
    /// Room major version (2 for androidx.room, 3 for androidx.room3).
    pub version: i64,
}

#[derive(Clone, Debug)]
pub struct Protobuf {
    pub protoc: Library,
    pub lite: bool,
    pub kotlin: bool,
}

#[derive(Clone, Debug)]
pub struct Crashlytics {
    pub upload_mappings: Given<bool>,
}

#[derive(Clone, Debug)]
pub struct BaselineProfile {
    pub from: Option<String>,
    pub automatic_generation: bool,
    pub dex_layout_optimization: bool,
    pub managed_devices: Vec<String>,
    pub use_connected_devices: bool,
}

#[derive(Clone, Debug)]
pub struct Coverage {
    /// Build types.
    pub measured_in: Vec<String>,
    pub jacoco: Option<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    Main,
    /// `src/test`.
    Unit,
    /// `src/androidTest`.
    Device,
    /// `src/testFixtures`.
    Fixtures,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Bucket {
    Api,
    Implementation,
    CompileOnly,
    CompileOnlyApi,
    RuntimeOnly,
    /// A direct dependency of the Android KMP runtime classpath, invisible to consumers.
    RuntimeClasspath,
    Ksp,
    Kapt,
    AnnotationProcessor,
}

const BUCKETS: [(&str, Bucket); 8] = [
    ("api", Bucket::Api),
    ("implementation", Bucket::Implementation),
    ("compileOnly", Bucket::CompileOnly),
    ("compileOnlyApi", Bucket::CompileOnlyApi),
    ("runtimeOnly", Bucket::RuntimeOnly),
    ("ksp", Bucket::Ksp),
    ("kapt", Bucket::Kapt),
    ("annotationProcessor", Bucket::AnnotationProcessor),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    /// The KMP source set that declared this dependency, before target expansion.
    pub source_set: Option<String>,
    pub scope: Scope,
    pub bucket: Bucket,
    /// The flavor, build type or full variant it is only for.
    pub only: Option<String>,
    pub on: On,
    /// Request the `testFixtures` capability/variant of `on`.
    pub test_fixtures: bool,
    /// Group, and name or all of the group.
    pub exclude: Vec<(String, Option<String>)>,
    pub transitive: bool,
    pub artifact: Option<Artifact>,
    pub from: Place,
    /// The feature that brings it, such as `hilt`, or `kotlin` for the standard library.
    pub via: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub extension: String,
    pub classifier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum On {
    /// A module by its path.
    Module(String),
    Library(Library),
    Platform(Library),
    /// A file relative to the module's folder.
    File(String),
}

/// A line in a file of the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub file: Arc<str>,
    pub line: u32,
    /// Its place among everything that a module gets: the defaults, then the preset, then the module's own file, each from top to bottom.
    pub order: (u8, crate::syntax::Pos),
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

impl Dependency {
    /// The configuration that Gradle has for it, such as `testDemoImplementation` or `kspTest`.
    pub fn configuration(&self) -> String {
        if self.bucket == Bucket::RuntimeClasspath { return "androidRuntimeClasspath".into(); }
        let bucket = BUCKETS.iter().find(|b| b.1 == self.bucket).map_or("", |b| b.0);
        if let Some(set) = &self.source_set {
            return if matches!(self.bucket, Bucket::Ksp | Bucket::Kapt) {
                format!("{bucket}{}", upper(set.strip_suffix("Main").unwrap_or(set)))
            } else {
                format!("{set}{}", upper(bucket))
            };
        }
        let scope = match self.scope {
            Scope::Main => "",
            Scope::Unit => "test",
            Scope::Device => "androidTest",
            Scope::Fixtures => "testFixtures",
        };
        let only = self.only.as_deref().unwrap_or("");
        let parts = if matches!(self.bucket, Bucket::Ksp | Bucket::Kapt) { [bucket, scope, only] } else { [scope, only, bucket] };
        let mut out = String::new();
        for p in parts.into_iter().filter(|p| !p.is_empty()) {
            if out.is_empty() { out.push_str(p) } else { out.push_str(&upper(p)) }
        }
        out
    }
}

fn order(at: Origin) -> (u8, crate::syntax::Pos) {
    (match at.by { By::Schema | By::Default(_) => 0, By::Preset(_) => 1, By::File => 2 }, at.pos)
}

/// With its first letter large, as Gradle joins words.
pub fn upper(word: &str) -> String {
    let mut c = word.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// `demoDebug`.
    pub name: String,
    /// One per dimension.
    pub flavors: Vec<String>,
    pub build_type: String,
}

impl Module {
    /// Every combination of flavors and build types; one without a name for a module without Android.
    pub fn variants(&self) -> Vec<Variant> {
        let Some(a) = &self.android else { return vec![Variant { name: String::new(), flavors: vec![], build_type: String::new() }] };
        a.variants()
    }

    /// The `google-services.json` that counts for a variant: that of the most specific source set, else the one in the module's folder.
    pub fn google_services_file(&self, root: &Path, v: &Variant) -> Option<PathBuf> {
        let dir = root.join(&self.dir);
        let join = |parts: &[String]| parts.iter().fold(String::new(), |n, p| if n.is_empty() { p.clone() } else { n + &upper(p) });
        let mut sets = vec![v.name.clone(), v.build_type.clone(), join(&v.flavors)];
        sets.extend(v.flavors.iter().cloned());
        sets.push("main".into());
        sets.iter().filter(|s| !s.is_empty()).map(|s| dir.join("src").join(s)).chain([dir.clone()])
            .map(|d| d.join("google-services.json")).find(|f| f.is_file())
    }

    /// Whether `googleServices` does nothing in this variant, because it may and there is no file.
    pub fn without_google_services(&self, root: &Path, v: &Variant) -> bool {
        self.features.google_services.as_ref().is_some_and(|g| g.optional_in.contains(&v.build_type))
            && self.google_services_file(root, v).is_none()
    }

    /// A `dynamicFeature` itself, not its tests.
    pub fn is_feature(&self) -> bool {
        !self.is_synthetic() && self.android.as_ref().is_some_and(|a| a.is_feature)
    }

    pub fn is_asset_pack(&self) -> bool {
        self.features.asset_pack.is_some()
    }

    /// The name of a feature in the bundle: the last part of its path, as Android's plugin has it.
    pub fn feature_name(&self) -> &str {
        self.path.rsplit(':').next().unwrap_or(&self.path)
    }

    pub fn is_synthetic(&self) -> bool {
        self.tests.is_some() || self.fixtures_of.is_some()
    }

    pub fn owner(&self) -> Option<&str> {
        self.tests.as_deref().or(self.fixtures_of.as_deref())
    }

    pub fn fixtures_android_resources(&self) -> bool {
        self.fixtures_of.is_some() && self.testing.fixtures.as_ref().is_some_and(|f| f.android_resources)
    }

    /// The tests on this computer as a module of their own, `:core:data@test`: they see what the module sees, the module itself and what is only for them.
    pub fn unit_tests(&self) -> Module {
        let mut m = self.clone();
        m.path = format!("{}@test", self.path);
        m.tests = Some(self.path.clone());
        m.fixtures_of = None;
        // KSP can give tests their own processor path.
        m.dependencies.retain(|d| match d.scope {
            Scope::Main => matches!(d.bucket, Bucket::Api | Bucket::Implementation | Bucket::RuntimeOnly)
                || d.bucket == Bucket::Kapt && !self.testing.separate_kapt
                || d.bucket == Bucket::Ksp && !self.testing.separate_ksp,
            Scope::Unit => true,
            Scope::Device | Scope::Fixtures => false,
        });
        // Of the features only those that change how code is compiled.
        m.features = Features { compose: self.features.compose.clone(), hilt: self.features.hilt.clone(), kotlin_serialization: self.features.kotlin_serialization, parcelize: self.features.parcelize, metro: self.features.metro.clone(), compiler_plugins: self.features.compiler_plugins.clone(), roborazzi: self.features.roborazzi, paparazzi: self.features.paparazzi, coverage: self.features.coverage.clone(),
            data_binding: self.features.data_binding.clone().filter(|_| self.kind == ModuleKind::AndroidLibrary && self.testing.include_android_resources), ..Default::default() };
        if let Some(a) = &mut m.android {
            a.namespace.push_str(".test");
            a.build_config = None;
        }
        m
    }

    /// The test fixtures of this module as a module of their own, `:core:data@testFixtures`.
    pub fn test_fixtures(&self) -> Module {
        let mut m = self.clone();
        m.path = format!("{}@testFixtures", self.path);
        m.tests = None;
        m.fixtures_of = Some(self.path.clone());
        m.dependencies.retain(|d| d.scope == Scope::Fixtures);
        m.features = Features { compose: self.features.compose.clone(), hilt: self.features.hilt.clone(), kotlin_serialization: self.features.kotlin_serialization, parcelize: self.features.parcelize, metro: self.features.metro.clone(), compiler_plugins: self.features.compiler_plugins.clone(), ..Default::default() };
        if let Some(a) = &mut m.android {
            a.namespace.push_str(".testFixtures");
            a.build_config = None;
        }
        m
    }

    /// The dependencies that count in a variant: those for all, and those for its flavors and its build type.
    pub fn dependencies_in<'m>(&'m self, scope: Scope, v: &'m Variant) -> impl Iterator<Item = &'m Dependency> {
        self.dependencies.iter().filter(move |d| {
            (d.scope == scope || (self.tests.is_some() || self.fixtures_of.is_some()) && scope == Scope::Main) && d.only.as_ref().is_none_or(|o| *o == v.build_type || *o == v.name || v.flavors.contains(o))
        })
    }
}

impl Android {
    pub fn platform(&self) -> String {
        match self.compile_sdk_minor {
            Some(n) => format!("{}.{n}", self.compile_sdk),
            None => self.compile_sdk.to_string(),
        }
    }

    pub fn variants(&self) -> Vec<Variant> {
        let mut all: Vec<Vec<String>> = vec![vec![]];
        for d in self.dimensions() {
            let names = || self.flavors.iter().filter(|f| f.dimension == d).map(|f| f.name.clone());
            all = all.iter().flat_map(|v| names().map(move |n| [v.as_slice(), &[n]].concat())).collect();
        }
        let mut out = vec![];
        for flavors in all {
            for b in &self.build_types {
                let name = flavors.iter().chain([&b.name]).fold(String::new(), |n, p| if n.is_empty() { p.clone() } else { n + &upper(p) });
                out.push(Variant { name, flavors: flavors.clone(), build_type: b.name.clone() });
            }
        }
        out
    }

    fn selected<'a>(&'a self, v: &'a Variant) -> impl Iterator<Item = &'a Flavor> + Clone {
        v.flavors.iter().filter_map(|n| self.flavors.iter().find(|f| &f.name == n))
    }

    pub fn device_for(&self, v: &Variant, defaults: &Testing) -> Testing {
        let mut t = defaults.clone();
        for f in self.selected(v).collect::<Vec<_>>().into_iter().rev() {
            if let Some(id) = &f.test_id { t.test_id = Some(id.clone()); }
            if let Some(runner) = &f.test_runner { t.runner = Some(runner.clone()); }
            for arg in &f.runner_arguments {
                t.runner_arguments.retain(|x| x.0 != arg.0);
                t.runner_arguments.push(arg.clone());
            }
        }
        t
    }

    pub fn target_for(&self, v: &Variant) -> Option<i64> {
        self.selected(v).find_map(|f| f.target_sdk).or(self.target_sdk)
    }

    pub fn min_for(&self, v: &Variant) -> i64 {
        self.selected(v).find_map(|f| f.min_sdk).unwrap_or(self.min_sdk)
    }

    /// A build type key wins over a flavor key. No key on an imported
    /// unsigned build type leaves the artifact for external signing.
    pub fn signing_for<'a>(&'a self, v: &'a Variant) -> Option<&'a str> {
        let bt = self.build_types.iter().find(|b| b.name == v.build_type);
        bt.and_then(|b| b.signing.as_deref())
            .or_else(|| self.selected(v).find_map(|f| f.signing.as_deref()))
            .or_else(|| (!bt.is_some_and(|b| b.unsigned)).then_some("debug"))
    }

    pub fn identity(&self, v: &Variant, outside: &Outside) -> Result<(String, Option<i64>, Option<String>), String> {
        let flavors = self.selected(v);
        let mut id = flavors.clone().find_map(|f| f.application_id.as_ref()).or(self.application_id.as_ref()).unwrap_or(&self.namespace).clone();
        let code = flavors.clone().find_map(|f| f.version_code.as_ref()).or(self.version_code.as_ref()).map(|n| outside.number(n)).transpose()?;
        let mut version = flavors.clone().find_map(|f| f.version_name.as_ref()).or(self.version_name.as_ref()).map(|n| outside.text(n)).transpose()?;
        let bt = self.build_types.iter().find(|b| b.name == v.build_type);
        let suffixes = flavors.map(|f| (&f.application_id_suffix, &f.version_name_suffix))
            .chain(bt.map(|b| (&b.application_id_suffix, &b.version_name_suffix)));
        for (app, name) in suffixes {
            if let Some(s) = app.as_deref().filter(|s| !s.is_empty()) {
                if !s.starts_with('.') { id.push('.'); }
                id.push_str(s);
            }
            if let (Some(s), Some(ver)) = (name, version.as_mut()) { ver.push_str(s); }
        }
        Ok((id, code, version))
    }


    /// Resolve only the winning value. A shadowed default can reference a local
    /// property that this flavor does not require.
    pub fn placeholders_for(&self, v: &Variant) -> std::collections::BTreeMap<&str, &Given<String>> {
        let flavors = v.flavors.iter().rev().filter_map(|n| self.flavors.iter().find(|f| f.name == *n));
        self.placeholders.iter().chain(flavors.flat_map(|f| &f.placeholders))
            .chain(self.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.placeholders))
            .map(|(n,g)| (n.as_str(), g)).collect()
    }


    pub fn abis_for(&self, v: &Variant) -> Vec<String> {
        let mut abis = self.packaging.abi_filters.clone();
        for f in self.selected(v) { abis.extend_from_slice(&f.abi_filters); }
        if let Some(t) = self.build_types.iter().find(|b| b.name == v.build_type) {
            abis.extend_from_slice(&t.abi_filters);
        }
        abis.sort();
        abis.dedup();
        abis
    }

    pub fn res_values_for(&self, v: &Variant) -> std::collections::BTreeMap<&str, &Given<String>> {
        let flavors = v.flavors.iter().rev().filter_map(|n| self.flavors.iter().find(|f| &f.name == n));
        self.res_values.iter().chain(flavors.flat_map(|f| &f.res_values))
            .chain(self.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.res_values))
            .map(|(n, g)| (n.as_str(), g)).collect()
    }

    pub fn generated_assets_for(&self, v: &Variant) -> std::collections::BTreeMap<&str, &AssetCopy> {
        let flavors = v.flavors.iter().rev().filter_map(|n| self.flavors.iter().find(|f| &f.name == n));
        self.generated_assets.iter().chain(flavors.flat_map(|f| &f.generated_assets))
            .chain(self.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.generated_assets))
            .map(|(n, g)| (n.as_str(), g)).collect()
    }

    pub fn rules_for<'a>(&'a self, v: &'a Variant) -> impl Iterator<Item = &'a KeepRules> {
        self.keep_rules.iter()
            .chain(v.flavors.iter().filter_map(|n| self.flavors.iter().find(|f| f.name == *n)).flat_map(|f| &f.keep_rules))
            .chain(self.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.keep_rules))
    }

    pub fn consumer_rules_for<'a>(&'a self, v: &'a Variant) -> impl Iterator<Item = &'a String> {
        self.consumer_keep_rules.iter()
            .chain(v.flavors.iter().filter_map(|n| self.flavors.iter().find(|f| f.name == *n)).flat_map(|f| &f.consumer_keep_rules))
            .chain(self.build_types.iter().filter(|b| b.name == v.build_type).flat_map(|b| &b.consumer_keep_rules))
    }

    /// In the order in which the flavors first name them.
    pub fn dimensions(&self) -> Vec<&str> {
        let mut out: Vec<&str> = vec![];
        for f in &self.flavors {
            if !out.contains(&f.dimension.as_str()) {
                out.push(&f.dimension);
            }
        }
        out
    }
}

impl Project {
    pub fn module(&self, path: &str) -> Option<&Module> {
        self.modules.binary_search_by(|m| m.path.as_str().cmp(path)).ok().map(|i| &self.modules[i])
    }

    pub fn publishing(&self, path: &str) -> Option<&Publishing> {
        self.publishing.get(path)
    }
}

// Reading.

/// The texts of a project, as they are on the disk or as an edit would leave them.
#[derive(Clone)]
pub struct Sources {
    pub root: PathBuf,
    pub project: Document,
    pub modules: Vec<ModuleSource>,
    pub catalog: Arc<Catalog>,
}

/// One module's file.
#[derive(Clone)]
pub struct ModuleSource {
    pub path: String,
    pub dir: String,
    pub doc: Document,
}

/// Reads and evaluates a project. All errors of all files are reported at once, in the order of the files.
pub fn load(root: &Path, given: &[(String, String)]) -> Result<Project, Vec<Diag>> {
    let sources = Sources::read(root)?;
    let outside = Outside::read(root, given).map_err(|m| vec![Diag { file: String::new(), line: 0, column: 0, message: m, hint: String::new() }])?;
    let e = Evaluated::new(&sources);
    let mut project = e.project()?;
    project.outside = outside;
    Ok(project)
}

fn io(file: &str, e: std::io::Error) -> Diag {
    Diag { file: file.into(), line: 1, column: 1, message: format!("cannot read it: {e}"), hint: String::new() }
}

impl Sources {
    pub fn read(root: &Path) -> Result<Sources, Vec<Diag>> {
        let read = |file: &str| std::fs::read(root.join(file)).map_err(|e| io(file, e)).and_then(|b| {
            String::from_utf8(b).map_err(|_| io(file, std::io::Error::other("it is not UTF-8 text")))
        });
        let text = read(FILE).map_err(|mut d| {
            d.hint = "the folder of a project has a tandoor.xdl with `project { ... }`".into();
            vec![d]
        })?;
        let catalog = match read(catalog::FILE) {
            Ok(t) => Some(t),
            Err(_) if !root.join(catalog::FILE).exists() => None,
            Err(d) => return Err(vec![d]),
        };
        let mut dirs = vec![];
        folders(root, "", &mut dirs).map_err(|d| vec![d])?;
        if let Ok(p) = parse(FILE, text.clone()) {
            // A folder that is named, but in a place that is not looked into.
            dirs.extend(named_folders(&p).into_iter().map(|n| n.1).filter(|d| !dirs.contains(d)).collect::<Vec<_>>());
        }
        let files = spread(&dirs, |d| read(&format!("{d}/{FILE}")).map(|t| (d.clone(), t))).into_iter().collect::<Result<Vec<_>, _>>();
        Sources::parse(root, text, catalog.as_deref(), files.map_err(|d| vec![d])?)
    }

    /// From texts: the project file, the version catalog, and per folder the file of a module.
    pub fn parse(root: &Path, project: String, catalog: Option<&str>, files: Vec<(String, String)>) -> Result<Sources, Vec<Diag>> {
        let mut errors = vec![];
        let project = parse(FILE, project).map_err(|d| vec![d])?;
        let catalog = catalog.map_or(Ok(Catalog::default()), |t| Catalog::parse(catalog::FILE, t)).map_err(|d| vec![d])?;
        let named = named_folders(&project);
        let mut modules = vec![];
        if project.blocks.len() >= 2 && project.blocks[0].head_text() == "project" {
            let mut root_doc = project.clone();
            root_doc.blocks = project.blocks[1..].to_vec();
            modules.push(ModuleSource { path: ":".into(), dir: String::new(), doc: root_doc });
        }
        let docs = spread(&files, |(dir, text)| parse(&format!("{dir}/{FILE}"), text.clone()));
        for ((dir, _), doc) in files.into_iter().zip(docs) {
            let path = named.iter().find(|n| n.1 == dir).map_or_else(|| dir.replace('/', ":"), |n| n.0.replace('.', ":"));
            match doc {
                Ok(doc) => modules.push(ModuleSource { path: format!(":{path}"), dir, doc }),
                Err(d) => errors.push(d),
            }
        }
        modules.sort_by(|a, b| a.path.cmp(&b.path));
        if !errors.is_empty() {
            errors.sort();
            return Err(errors);
        }
        Ok(Sources { root: root.into(), project, modules, catalog: Arc::new(catalog) })
    }

    /// A module by `:core:data`, `:projects.core.data` or its folder.
    pub fn find(&self, name: &str) -> Option<usize> {
        let path = if name == ":projects" {
            ":".to_string()
        } else {
            match name.strip_prefix(":projects.") {
                Some(p) => format!(":{}", p.replace('.', ":")),
                None => name.to_string(),
            }
        };
        self.modules.iter().position(|m| {
            m.path == path
                || (!m.dir.is_empty() && (m.dir == name || m.doc.file == name))
                || (m.dir.is_empty() && name == ".")
        })
    }
}

/// `modules [name: "folder"]` of the project file, read before anything is checked.
fn named_folders(project: &Document) -> Vec<(String, String)> {
    let Some(Kind::Map(m)) = project.blocks.first().and_then(|b| b.get("modules")).map(|p| &p.value.kind) else { return vec![] };
    let text = |v: &Value| match &v.kind {
        Kind::Str(s) | Kind::Ident(s) => Some(s.trim_matches('/').to_string()),
        _ => None,
    };
    m.iter().filter_map(|e| Some((text(&e.key)?, text(&e.value)?))).collect()
}

/// Every folder below the root with a build file. What tools write and what holds sources is not looked into.
fn folders(root: &Path, dir: &str, out: &mut Vec<String>) -> Result<(), Diag> {
    let here = if dir.is_empty() { root.to_path_buf() } else { root.join(dir) };
    for e in std::fs::read_dir(&here).map_err(|e| io(dir, e))? {
        let e = e.map_err(|e| io(dir, e))?;
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == FILE && !dir.is_empty() {
            out.push(dir.into());
        }
        if name.starts_with('.') || matches!(name, "src" | "build" | "node_modules") || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        folders(root, &if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }, out)?;
    }
    Ok(())
}

/// `f` of each, in order. With many modules, on several cores: they do not need each other.
fn spread<'t, T: Sync, R: Send>(all: &'t [T], f: impl Fn(&'t T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(all.len() / 32).min(8);
    if threads < 2 {
        return all.iter().map(f).collect();
    }
    std::thread::scope(|s| {
        let parts: Vec<_> = all.chunks(all.len().div_ceil(threads)).map(|part| s.spawn({ let f = &f; move || part.iter().map(f).collect::<Vec<R>>() })).collect();
        parts.into_iter().flat_map(|p| p.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    })
}

// Evaluating.

/// The values in effect of every module, and what is wrong with them.
pub struct Evaluated<'a> {
    pub s: &'static Schema,
    pub sources: &'a Sources,
    pub rules: Rules<'a>,
    pub project: Option<Rec<'a>>,
    /// As in `Sources::modules`; none when even the kind of the module is unclear.
    pub modules: Vec<Option<(Rec<'a>, Option<usize>)>>,
    pub errors: Vec<Diag>,
}

impl<'a> Evaluated<'a> {
    pub fn new(sources: &'a Sources) -> Evaluated<'a> {
        let s = Schema::tandoor();
        let mut errors = vec![];
        let none = Rules::none(s);
        let mut project = None;
        let project_head = sources.project.blocks.first().filter(|b| b.head_text() == "project");
        let checked = match project_head {
            Some(block) => check_block(s, &none, &sources.project, block, true, &mut errors),
            None => check(s, &none, &sources.project, true, &mut errors),
        };
        if let Some((root, _)) = checked {
            if &*s.scopes[root].block == "project" {
                let mut m = Merge::new(s, &none, &sources.project);
                project = Some(m.root(root, None, &sources.project.blocks[0]));
                errors.append(&mut m.errors);
            } else {
                let at = sources.project.blocks[0].span.start;
                errors.push(sources.project.error(at, "the tandoor.xdl at the top describes the project, not a module", "write `project { name \"...\" }` here and move the module into a folder"));
            }
        }
        let rules = Rules::read(s, &sources.project, true, &mut errors);
        // What a wrong rule says about every module would only repeat its error.
        let usable = errors.is_empty();
        let each = spread(&sources.modules, |m| {
            let mut found = vec![];
            let rec = check(s, &rules, &m.doc, true, &mut found).and_then(|(root, preset)| {
                let b = &m.doc.blocks[0];
                if &*s.scopes[root].block == "project" {
                    found.push(m.doc.error(b.span.start, "a project stands in the folder at the top only", "write the kind of the module, such as `androidLibrary { ... }`"));
                    return None;
                }
                let mut merge = Merge::new(s, &rules, &m.doc);
                let rec = merge.root(root, preset, b);
                found.append(&mut merge.errors);
                Some((rec, preset))
            });
            (rec, found)
        });
        let mut modules = Vec::with_capacity(each.len());
        for (rec, mut found) in each {
            if usable || rec.is_some() {
                errors.append(&mut found);
            }
            modules.push(rec);
        }
        errors.sort();
        errors.dedup();
        Evaluated { s, sources, rules, project, modules, errors }
    }

    /// The file and line of an origin; `doc` is the module's own file.
    pub fn place(&self, doc: &'a Document, at: Origin) -> (&'a str, u32) {
        let doc = match at.by {
            By::File => doc,
            By::Schema => return ("tandoor.xdls", self.s.doc.at(at.pos).0),
            _ => &self.sources.project,
        };
        (&doc.file, doc.at(at.pos).0)
    }

    /// The plain structs, or every error there is.
    pub fn project(&self) -> Result<Project, Vec<Diag>> {
        let mut errors = self.errors.clone();
        let Some(rec) = self.project.as_ref().filter(|_| errors.is_empty()) else { return Err(errors) };
        let own: Arc<str> = Arc::from(FILE);
        let mut b = Build { e: self, doc: &self.sources.project, file: own.clone(), own: own.clone(), errors: vec![] };
        let p = b.see(rec);
        let tools = b.rec(p, "tools");
        let mut project = Project {
            root: self.sources.root.clone(),
            name: b.text(p, "name").unwrap_or_default(),
            repositories: b.repositories(p),
            force: b.force(p),
            replace: b.replace(p),
            metadata_rules: b.metadata_rules(p),
            default_variant: b.text(p, "defaultVariant"),
            kotlin_version: tools.and_then(|t| b.version(t, "kotlin")).unwrap_or_default(),
            ksp_version: tools.and_then(|t| b.version(t, "ksp")),
            android_plugin: tools.and_then(|t| {
                let version = b.version(t, "androidPlugin")?;
                let plugin = AndroidPlugin::parse(&version);
                if plugin.is_none() {
                    b.error(b.get(t, "androidPlugin")?.at, format!("unsupported Android plugin {version}"), "use 9.3.2, 9.3.3, 9.5.3 or 9.6.0-alpha08");
                }
                plugin
            }).unwrap_or_default(),
            android_builder: tools.and_then(|t| b.version(t, "androidBuilder")),
            android_build_tools: tools.and_then(|t| b.text(t, "androidBuildTools")),
            modules: Vec::with_capacity(self.modules.len()),
            publishing: std::collections::BTreeMap::new(),
            outside: Outside::default(),
        };
        errors.append(&mut b.errors);
        let numbers: Vec<usize> = (0..self.modules.len()).collect();
        let built = spread(&numbers, |&i| {
            let (m, (rec, preset)) = (&self.sources.modules[i], self.modules[i].as_ref()?);
            let mut b = Build { e: self, doc: &m.doc, file: Arc::from(m.doc.file.as_str()), own: own.clone(), errors: vec![] };
            let mut targets = vec![];
            if &*self.s.scopes[rec.scope].block == "kmpLibrary" {
                let r = See(rec);
                let mut overrides = BTreeMap::new();
                let mut active = std::collections::BTreeSet::new();
                for prop in &self.s.scopes[self.s.scope("KmpSets").unwrap()].props {
                    for parent in [Some(r), b.rec(r, "sourceSets")].into_iter().flatten() {
                        let Some(set) = b.rec(parent, &prop.name) else { continue };
                        if b.get(set,"dependsOn").is_some() && overrides.insert(prop.name.to_string(), b.texts(set, "dependsOn")).is_some() {
                            b.error(set.0.at, format!("duplicate dependsOn declaration for {}", prop.name), "declare its parents once");
                        }
                    }
                }
                let jvm_leaf_name = b.rec(r, "jvm")
                    .or_else(|| b.rec(r, "targets").and_then(|t| b.rec(t, "jvm")))
                    .and_then(|cfg| b.text(cfg, "name"));
                for (name, item) in b.map(r, "customSourceSets") {
                    let Val::Rec(set) = &item.val else { continue };
                    if Kmp::standard_set(&name) || !(name.ends_with("Main") || name.ends_with("Test"))
                        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || name.as_bytes()[0].is_ascii_digit() {
                        b.error(item.at, format!("invalid custom KMP source set {name}"), "use a new identifier ending in Main or Test");
                        continue;
                    }
                    let is_custom_jvm_leaf = jvm_leaf_name.as_deref()
                        .is_some_and(|n| name == format!("{n}Main") || name == format!("{n}Test"));
                    if b.get(See(set), "dependsOn").is_some() || !is_custom_jvm_leaf {
                        overrides.insert(name, b.texts(See(set), "dependsOn"));
                    }
                }
                for (target, konan) in [("android", None), ("jvm", None), ("macosArm64", Some("macos_arm64")),
                    ("iosSimulatorArm64", Some("ios_simulator_arm64")), ("iosArm64", Some("ios_arm64")), ("linuxX64", Some("linux_x64"))] {
                    let direct = b.rec(r, target);
                    let grouped = b.rec(r, "targets").and_then(|t| b.rec(t, target));
                    if direct.is_some() && grouped.is_some() {
                        b.error(rec.at, format!("duplicate KMP target {target}"), "declare the target once");
                    }
                    let Some(cfg) = direct.or(grouped) else { continue };
                    let target_name = if target == "jvm" {
                        match b.text(cfg, "name") {
                            Some(name) => {
                                let reserved = matches!(name.as_str(), "common" | "android" | "native" | "apple" | "ios" | "macos" | "macosArm64" | "iosSimulatorArm64" | "iosArm64" | "linuxX64");
                                if name.is_empty() || reserved || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || name.as_bytes()[0].is_ascii_digit() {
                                    b.error(b.get(cfg, "name").map_or(cfg.0.at, |i| i.at), format!("invalid KMP JVM target name {name}"), "use an identifier such as desktop");
                                    target.to_string()
                                } else { name }
                            }
                            None => target.to_string(),
                        }
                    } else { target.to_string() };
                    let host_test = target == "android" && b.flag(cfg, "hostTest");
                    let device_test = target == "android" && b.flag(cfg, "deviceTest");
                    let mut framework_exports = vec![];
                    let framework = if konan.is_some() && target != "linuxX64" {
                        b.rec(cfg, "framework").map(|f| {
                            let name = b.text(f, "baseName").unwrap_or_default();
                            if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || name.as_bytes()[0].is_ascii_digit() {
                                b.error(f.0.at, "invalid Apple framework name", "use an identifier such as Shared");
                            }
                            framework_exports = b.notations(f, "export");
                            (name, b.flag(f, "isStatic"))
                        })
                    } else { None };
                    let test_modules = if konan.is_some() && target != "linuxX64" {
                        b.modules_in(cfg, "testModules")
                    } else { vec![] };
                    let test_suites = if konan.is_some() && target != "linuxX64" {
                        b.map(cfg, "testSuites").filter_map(|(name, item)| {
                            let Val::Rec(suite) = &item.val else { return None };
                            let suite = See(suite);
                            Some((name, NativeTestSuite {
                                include_tests: b.texts(suite, "includeTests"),
                                exclude_tests: b.texts(suite, "excludeTests"),
                            }))
                        }).collect()
                    } else { BTreeMap::new() };
                    let hierarchy = [false, true].map(|test| match Kmp::resolve_for(target, &target_name, host_test, test, &overrides) {
                        Ok(graph) => { active.extend(graph.sets.iter().cloned()); graph }
                        Err(message) => { b.error(cfg.0.at, message, "check source set dependsOn entries"); KmpHierarchy::default() }
                    });
                    let device_hierarchy = device_test.then(|| match Kmp::resolve_device(&overrides) {
                        Ok(graph) => { active.extend(graph.sets.iter().cloned()); graph }
                        Err(message) => { b.error(cfg.0.at, message, "check device source set dependsOn entries"); KmpHierarchy::default() }
                    });
                    targets.push(Some((Kmp { project: m.path.clone(), target, target_name, konan, framework, framework_exports, host_test, device_test, device_hierarchy, test_modules, test_suites, hierarchy }, cfg)));
                }
                for name in overrides.keys().filter(|n| !active.contains(*n)) {
                    b.error(rec.at, format!("unused KMP source set {name}"), "connect the set to a declared target with dependsOn");
                }
                if targets.is_empty() { b.error(rec.at, "kmpLibrary needs a target", "declare jvm {}, android { ... } or a native target"); }
            } else { targets.push(None); }
            let modules = targets.into_iter().enumerate().map(|(i, target)| {
                let (mut module, publishing) = b.module(m, rec, preset.map(|p| self.rules.presets[p].name), &project.name, &project.kotlin_version, project.android_plugin, target);
                if i > 0 { module.path.push_str(&format!("@{}", module.kotlin.kmp.as_ref().unwrap().target)); }
                (module, publishing)
            }).collect::<Vec<_>>();
            Some((modules, b.errors))
        });
        for (modules, mut found) in built.into_iter().flatten() {
            for (module, publishing) in modules {
                if let Some(pub_meta) = publishing {
                    project.publishing.insert(module.path.clone(), pub_meta);
                }
                project.modules.push(module);
            }
            errors.append(&mut found);
        }
        project.modules.sort_by(|a,b| a.path.cmp(&b.path));
        let mut platforms = std::collections::BTreeMap::<String, std::collections::BTreeMap<&str, String>>::new();
        for module in &project.modules {
            if let Some(k) = &module.kotlin.kmp {
                platforms.entry(k.project.clone()).or_default().insert(k.target, module.path.clone());
            }
        }
        for module in &mut project.modules {
            let target = module.kotlin.kmp.as_ref().map_or(if module.android.is_some() { "android" } else { "jvm" }, |k| k.target);
            for d in &mut module.dependencies {
                let On::Module(path) = &mut d.on else { continue };
                let Some(choices) = platforms.get(path) else { continue };
                let wanted = if d.bucket == Bucket::Ksp { "jvm" } else { target };
                if let Some(selected) = choices.get(wanted).or_else(|| (wanted == "android").then(|| choices.get("jvm")).flatten()) {
                    path.clone_from(selected);
                } else {
                    errors.push(Diag { file: module.file.clone(), line: d.from.line, column: 1, message: format!("{path} has no {wanted} target for {}", module.path), hint: format!("declare {wanted} in {path}") });
                }
            }
            if let Some(k) = &mut module.kotlin.kmp {
                for export in &mut k.framework_exports {
                    let On::Module(path) = export else { continue };
                    let Some(choices) = platforms.get(path) else { continue };
                    if let Some(selected) = choices.get(target) {
                        path.clone_from(selected);
                    } else {
                        errors.push(Diag { file: module.file.clone(), line: 1, column: 1, message: format!("{path} has no {target} target for {} framework export", module.path), hint: format!("declare {target} in {path}") });
                    }
                }
                for path in &mut k.test_modules {
                    let Some(choices) = platforms.get(path) else { continue };
                    if let Some(selected) = choices.get(target) {
                        path.clone_from(selected);
                    } else {
                        errors.push(Diag { file: module.file.clone(), line: 1, column: 1, message: format!("{path} has no {target} target for {} testModules", module.path), hint: format!("declare {target} in {path}") });
                    }
                }
            }
        }
        if let (Some(v), Some(i)) = (&project.default_variant, b.get(p, "defaultVariant")) {
            let mut names: Vec<String> = project.modules.iter().flat_map(|m| m.variants()).map(|v| v.name).collect();
            names.sort();
            names.dedup();
            if !names.contains(v) {
                b.error(i.at, format!("no module has the variant '{v}'{}", mean(v, &names)), "a variant is named after its flavors and its build type, such as demoDebug");
            }
        }
        errors.append(&mut b.errors);
        errors.extend(crate::relations::check(&project));
        if errors.is_empty() {
            return Ok(project);
        }
        errors.sort();
        errors.dedup();
        Err(errors)
    }
}

/// A block in effect, while it is turned into a struct.
#[derive(Clone, Copy)]
struct See<'e, 'a>(&'e Rec<'a>);

struct Build<'e, 'a> {
    e: &'e Evaluated<'a>,
    /// The file of the module at hand.
    doc: &'a Document,
    /// Its name, and that of the project file, shared by all that points there.
    file: Arc<str>,
    own: Arc<str>,
    errors: Vec<Diag>,
}

impl<'e, 'a> Build<'e, 'a> {
    fn see(&self, r: &'e Rec<'a>) -> See<'e, 'a> {
        See(r)
    }

    fn get(&self, r: See<'e, 'a>, name: &str) -> Option<&'e Item<'a>> {
        debug_assert!(self.e.s.scopes[r.0.scope].props.iter().any(|p| &*p.name == name), "{} has no {name}", self.e.s.scopes[r.0.scope].name);
        r.0.get(self.e.s, name)
    }

    fn error(&mut self, at: Origin, message: impl Into<String>, hint: impl Into<String>) {
        let doc = if at.by == By::File { self.doc } else { &self.e.sources.project };
        self.errors.push(doc.error(at.pos, message, hint));
    }

    fn at(&self, at: Origin) -> Place {
        let (file, line) = self.e.place(self.doc, at);
        let file = match at.by {
            By::File => self.file.clone(),
            By::Schema => Arc::from(file),
            _ => self.own.clone(),
        };
        Place { file, line, order: order(at) }
    }

    fn one(&self, r: See<'e, 'a>, name: &str) -> Option<&'a Kind> {
        match &self.get(r, name)?.val {
            Val::One(v) => Some(&v.kind),
            _ => None,
        }
    }

    fn text(&self, r: See<'e, 'a>, name: &str) -> Option<String> {
        match self.one(r, name)? {
            Kind::Str(s) | Kind::Sym(s) => Some(s.to_string()),
            _ => None,
        }
    }

    fn int(&self, r: See<'e, 'a>, name: &str) -> Option<i64> {
        match self.one(r, name)? {
            Kind::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn flag(&self, r: See<'e, 'a>, name: &str) -> bool {
        matches!(self.one(r, name), Some(Kind::Bool(true)))
    }

    fn items(&self, r: See<'e, 'a>, name: &str) -> &'e [Item<'a>] {
        match self.get(r, name).map(|i| &i.val) {
            Some(Val::List { items, .. }) => items,
            _ => &[],
        }
    }

    fn texts(&self, r: See<'e, 'a>, name: &str) -> Vec<String> {
        self.items(r, name).iter().filter_map(text_of).collect()
    }

    fn rec(&self, r: See<'e, 'a>, name: &str) -> Option<See<'e, 'a>> {
        match &self.get(r, name)?.val {
            Val::Rec(r) => Some(See(r)),
            _ => None,
        }
    }

    fn map(&self, r: See<'e, 'a>, name: &str) -> impl Iterator<Item = (String, &'e Item<'a>)> {
        let entries: &'e [_] = match self.get(r, name).map(|i| &i.val) {
            Some(Val::Map { entries, .. }) => entries,
            _ => &[],
        };
        entries.iter().map(|(k, v)| (plain(k), v))
    }

    fn source(&self, i: &Item<'a>) -> Option<Source> {
        let Val::Rec(r) = &i.val else { return None };
        let kinds = [("localProperty", SourceKind::LocalProperty), ("property", SourceKind::Property), ("env", SourceKind::Environment)];
        let (kind, name) = kinds.iter().find_map(|(p, k)| r.get(self.e.s, p).map(|n| (*k, n)))?;
        let otherwise = r.get(self.e.s, "otherwise").and_then(|o| if let Val::One(v) = &o.val { Some(plain(v)) } else { None });
        Some(Source { kind, name: text_of(name)?, otherwise, at: self.at(i.at).to_string() })
    }

    fn given<T>(&self, r: See<'e, 'a>, name: &str, here: impl Fn(&Kind) -> Option<T>) -> Option<Given<T>> {
        let i = self.get(r, name)?;
        match &i.val {
            Val::One(v) => here(&v.kind).map(Given::Here),
            _ => self.source(i).map(Given::From),
        }
    }

    fn switch(&self, r: See<'e, 'a>, name: &str) -> Option<Given<bool>> {
        self.given(r, name, |k| if let Kind::Bool(b) = k { Some(*b) } else { None })
    }

    fn given_text(&self, r: See<'e, 'a>, name: &str) -> Option<Given<String>> {
        self.given(r, name, |k| if let Kind::Str(s) = k { Some(s.to_string()) } else { None })
    }

    fn version(&mut self, r: See<'e, 'a>, name: &str) -> Option<String> {
        let i = self.get(r, name)?;
        match self.one(r, name)? {
            Kind::Str(s) => Some(s.to_string()),
            Kind::Sym(s) => {
                let found = match s.strip_prefix("libs.versions.") {
                    Some(n) => self.e.sources.catalog.version(n).map(String::from),
                    None => Err(format!(":{s} is not a version")),
                };
                found.map_err(|m| self.error(i.at, m, "a version is \"1.2.3\" or :libs.versions.name")).ok()
            }
            _ => None,
        }
    }

    fn force(&mut self, r: See<'e, 'a>) -> Vec<Library> {
        let mut all = vec![];
        for i in self.items(r, "force") {
            let Val::One(v) = &i.val else { continue };
            for on in self.notation(v, i.at) {
                match on {
                    On::Library(l) if l.version.is_some() => all.push(l),
                    _ => self.error(i.at, "a forced library needs its version", "write \"group:name:version\""),
                }
            }
        }
        all
    }

    fn replace(&mut self, r: See<'e, 'a>) -> Vec<((String, String), On)> {
        let mut all = vec![];
        for (name, i) in self.map(r, "replace").collect::<Vec<_>>() {
            let Val::One(v) = &i.val else { continue };
            let old = name.split_once(':').filter(|(g, n)| !g.is_empty() && !n.is_empty() && !n.contains(':'));
            let Some((group, name)) = old else {
                self.error(i.at, format!("\"{name}\" is not a library"), "on the left stands \"group:name\", without a version");
                continue;
            };
            match &self.notation(v, i.at)[..] {
                [on @ On::Module(_)] => all.push(((group.into(), name.into()), on.clone())),
                [on @ On::Library(l)] if l.version.is_some() => all.push(((group.into(), name.into()), on.clone())),
                [] => {}
                _ => self.error(i.at, "what comes in its place is one library with its version, or a module", "write \"group:name:version\" or :projects.folder"),
            }
        }
        all
    }

    fn metadata_rules(&mut self, r: See<'e, 'a>) -> Vec<MetadataRule> {
        let mut all = vec![];
        for i in self.items(r, "metadataRules") {
            let Val::Rec(x) = &i.val else { continue };
            let x = See(x);
            let module = self.text(x, "module").unwrap_or_default();
            if parts_of(&module) > 3 || module.split(':').any(|p| p.is_empty() || p.contains(char::is_whitespace)) {
                self.error(self.get(x, "module").map_or(i.at, |m| m.at), format!("\"{module}\" is not a library"), "write \"group\", \"group:name\" or \"group:name:version\", with * for anything");
            }
            let mut rule = MetadataRule { module, variants: self.texts(x, "variants"), align: self.text(x, "alignGroup"), ..Default::default() };
            for (at, on) in self.notations_at(x, "addDependency") {
                match on {
                    On::Library(l) if l.version.is_some() => rule.add.push(l),
                    _ => self.error(at, "a dependency that a library should have named needs its version", "write \"group:name:version\""),
                }
            }
            for i in self.items(x, "removeDependency") {
                let Some(t) = text_of(i) else { continue };
                if parts_of(&t) > 2 || t.split(':').any(|p| p.is_empty() || p.contains(char::is_whitespace)) {
                    self.error(i.at, format!("\"{t}\" is not a dependency to remove"), "write \"group:name\" or \"group\", without a version");
                }
                rule.remove.push(t);
            }
            for i in self.items(x, "addCapability") {
                let Some(t) = text_of(i) else { continue };
                match t.split(':').collect::<Vec<_>>()[..] {
                    [g, n] if !g.is_empty() && !n.is_empty() && !t.contains([' ', '*']) => rule.capabilities.push((g.into(), n.into())),
                    _ => self.error(i.at, format!("\"{t}\" is not a capability"), "write \"group:name\", without a version"),
                }
            }
            if rule.align.as_deref() == Some("") {
                self.error(i.at, "`alignGroup` needs a name", "rules with the same name get one version");
            }
            if rule.align.is_some() && parts_of(&rule.module) == 3 {
                self.error(i.at, "`alignGroup` decides the version, so `module` cannot name one", "write \"group\" or \"group:name\"");
            }
            // A variant has no version of its own, only the whole library has.
            if rule.align.is_some() && !rule.variants.is_empty() {
                self.error(i.at, "`alignGroup` is for whole libraries, and `variants` names a part of them", "write two rules");
            }
            if rule.align.is_none() && rule.add.is_empty() && rule.remove.is_empty() && rule.capabilities.is_empty() {
                self.error(i.at, "this rule changes nothing", "add `addDependency`, `removeDependency`, `addCapability` or `alignGroup`");
            }
            all.push(rule);
        }
        all
    }

    fn repositories(&mut self, r: See<'e, 'a>) -> Vec<Repository> {
        let address = |i: &Item| match &i.val {
            Val::One(Value { kind: Kind::Sym(s), .. }) => Some(match &**s {
                "google" => Address::Google,
                "mavenCentral" => Address::MavenCentral,
                _ => Address::GradlePluginPortal,
            }),
            _ => text_of(i).map(Address::Url),
        };
        let mut all = vec![];
        for i in self.items(r, "repositories") {
            let Val::Rec(x) = &i.val else {
                all.extend(address(i).map(|at| Repository { at, ..Repository::default() }));
                continue;
            };
            let x = See(x);
            let Some(at) = self.get(x, "url").and_then(address) else { continue };
            let (user, password, token) = (self.given_text(x, "user"), self.given_text(x, "password"), self.given_text(x, "token"));
            let access = match (user, password, token) {
                (Some(user), Some(password), None) => Some(Access::Login { user, password }),
                (None, None, Some(token)) => Some(match self.text(x, "header") {
                    Some(header) => Access::Token { header, before: "", token },
                    None => Access::Token { header: "Authorization".into(), before: "Bearer ", token },
                }),
                (None, None, None) => None,
                _ => {
                    self.error(i.at, "this is not a whole login", "write `user` and `password`, or `token`");
                    None
                }
            };
            let only = self.texts(x, "only");
            let exclusive = self.flag(x, "exclusive");
            if exclusive && only.is_empty() {
                self.error(i.at, "an exclusive repository must say for what", "add `only [\"com.company.*\"]`");
            }
            let module_directory = self.text(x, "moduleDirectory");
            if let Some(dir) = &module_directory {
                let plain = dir.replace("[revision]", "version").replace("[module]", "module")
                    .replace("[organisation]", "group").replace("[organisationPath]", "group/path");
                if !dir.contains("[revision]") || plain.split('/').any(|s| s.is_empty() || s == "." || s.contains("..")
                    || !s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))) {
                    self.error(i.at, "invalid moduleDirectory", "use a relative directory such as sdk-[revision]");
                }
                if !exclusive || only.is_empty() || only.iter().any(|c| c.split(':').count() != 3
                    || c.split(':').any(|s| s.is_empty() || s.contains('*'))) {
                    self.error(i.at, "moduleDirectory needs exclusive, exact coordinates", "use only with group:name:version and exclusive true");
                }
            }
            all.push(Repository { at, only, except: self.texts(x, "except"), exclusive, access, module_directory });
        }
        for (r, i) in all.iter().zip(self.items(r, "repositories")) {
            let Address::Url(u) = &r.at else { continue };
            if u.split_once("://").is_none_or(|(s, rest)| !["https", "http", "file"].contains(&s) || rest.split('/').next().is_some_and(|h| h.contains('@'))) {
                self.error(i.at, format!("\"{u}\" is not the address of a repository"), "it starts with https:// and has no login in it; for that there are `user` and `password`");
            }
        }
        all
    }

    /// `:projects.core.data` (or `:projects` for root module `:`) or, for a value that must be one, an error.
    fn module_named(&mut self, name: &str, at: Origin) -> Option<String> {
        let path = if name == "projects" {
            ":".to_string()
        } else {
            let Some(p) = name.strip_prefix("projects.") else {
                self.error(at, format!(":{name} is not a module"), "a module is written :projects.folder.folder");
                return None;
            };
            format!(":{}", p.replace('.', ":"))
        };
        let modules = &self.e.sources.modules;
        if modules.binary_search_by(|m| m.path.as_str().cmp(&path)).is_ok() {
            return Some(path);
        }
        // Gradle writes `data-test` as `dataTest`; people coming from there will too.
        let shown = |m: &ModuleSource| if m.path == ":" { ":projects".to_string() } else { format!(":projects{}", m.path.replace(':', ".")) };
        let camel = |s: &str| s.replace(['-', '_'], "").to_lowercase();
        let hint = match modules.iter().find(|m| camel(&shown(m)) == camel(&format!(":{name}"))) {
            Some(m) => format!("; did you mean '{}'?", shown(m)),
            None => mean(&format!(":{name}"), modules.iter().map(shown)),
        };
        let dir = name.strip_prefix("projects.").map_or_else(String::new, |p| p.replace('.', "/"));
        let fix = if dir.is_empty() { format!("define a root module block in {FILE}") } else { format!("a module is a folder with a {FILE}, here {dir}/{FILE}") };
        self.error(at, format!("there is no module :{name}{hint}"), fix);
        None
    }

    fn module_in(&mut self, r: See<'e, 'a>, name: &str) -> Option<String> {
        let at = self.get(r, name)?.at;
        let text = self.text(r, name)?;
        self.module_named(&text, at)
    }

    fn modules_in(&mut self, r: See<'e, 'a>, name: &str) -> Vec<String> {
        self.items(r, name).iter().filter_map(|i| self.module_named(&text_of(i)?, i.at)).collect()
    }

    /// What a notation stands for; several things for a bundle.
    fn notation(&mut self, v: &Value, at: Origin) -> Vec<On> {
        match &v.kind {
            Kind::Str(s) => match Library::parse(s) {
                Some(l) => vec![On::Library(l)],
                None => {
                    self.error(at, format!("\"{s}\" is not a library"), "write \"group:name:version\", :libs.name or :projects.folder");
                    vec![]
                }
            },
            Kind::Sym(s) if &**s == "projects" || s.starts_with("projects.") => self.module_named(s, at).map(On::Module).into_iter().collect(),
            Kind::Sym(s) => {
                let found = match s.strip_prefix("libs.") {
                    Some(n) => self.e.sources.catalog.libraries(n).map(|l| l.iter().cloned().map(On::Library).collect()),
                    None => Err(format!(":{s} is neither a library nor a module")),
                };
                found.unwrap_or_else(|m| {
                    self.error(at, m, "a library is :libs.name, a module is :projects.folder");
                    vec![]
                })
            }
            _ => vec![],
        }
    }

    fn notations(&mut self, r: See<'e, 'a>, name: &str) -> Vec<On> {
        self.items(r, name).into_iter().filter_map(|i| if let Val::One(v) = &i.val { Some((v, i.at)) } else { None }).flat_map(|(v, at)| self.notation(v, at)).collect()
    }

    /// Like `notations`, each with the place that names it.
    fn notations_at(&mut self, r: See<'e, 'a>, name: &str) -> Vec<(Origin, On)> {
        self.items(r, name).iter().filter_map(|i| if let Val::One(v) = &i.val { Some((v, i.at)) } else { None })
            .flat_map(|(v, at)| self.notation(v, at).into_iter().map(move |on| (at, on)).collect::<Vec<_>>()).collect()
    }

    /// Libraries with a version, for a tool that has nothing to do with the versions of the project.
    fn tool_libraries(&mut self, r: See<'e, 'a>, name: &str) -> Vec<Library> {
        let mut all = vec![];
        for (at, on) in self.notations_at(r, name) {
            match on {
                On::Library(l) if l.version.is_some() => all.push(l),
                _ => self.error(at, format!("'{name}' takes libraries with their versions"), "write \"group:name:version\" or :libs.name"),
            }
        }
        all
    }

    /// The version of a tool whose major versions Tandoor knows how to run.
    fn tool_version(&mut self, r: See<'e, 'a>, tool: &str) -> String {
        let version = self.version(r, "version").unwrap_or_default();
        if let Some(at) = self.get(r, "version").map(|i| i.at).filter(|_| !version.is_empty() && !(version.starts_with("1.") && version.bytes().all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)))) {
            self.error(at, format!("Tandoor cannot run {tool} {version}"), format!("use a version 1.x of {tool}"));
        }
        version
    }

    fn chosen(&self, r: See<'e, 'a>) -> Chosen {
        Chosen { sources: self.get(r, "sources").map(|_| self.texts(r, "sources")), include: self.texts(r, "include"), exclude: self.texts(r, "exclude") }
    }

    fn library(&mut self, r: See<'e, 'a>, name: &str) -> Option<Library> {
        let i = self.get(r, name)?;
        let found = match &i.val {
            Val::One(v) => self.notation(v, i.at),
            _ => vec![],
        };
        match &found[..] {
            [On::Library(l)] => Some(l.clone()),
            [] if matches!(i.val, Val::One(_)) => None,
            _ => {
                self.error(i.at, format!("'{name}' takes one library"), "write :libs.name or \"group:name:version\"");
                None
            }
        }
    }

    fn dependencies(&mut self, r: See<'e, 'a>, prop: &str, scope: Scope, only: Option<&str>, via: Option<&'static str>, out: &mut Vec<Dependency>) {
        let Some(d) = self.rec(r, prop) else { return };
        self.buckets(d, scope, only, via, out);
    }

    fn buckets(&mut self, d: See<'e, 'a>, scope: Scope, only: Option<&str>, via: Option<&'static str>, out: &mut Vec<Dependency>) {
        let local = (self.e.s.scopes[d.0.scope].name.as_ref() == "KmpAndroidMain")
            .then_some(("runtimeClasspath", Bucket::RuntimeClasspath));
        for (name, bucket) in BUCKETS.into_iter().chain(local) {
            for i in self.items(d, name) {
                if bucket == Bucket::Kapt && matches!(scope, Scope::Device | Scope::Fixtures) {
                    self.error(i.at, "kapt is supported for main and unit test sources only", "use dependencies or testDependencies.unit");
                    continue;
                }
                let mut add = |b: &mut Self, on: On, test_fixtures: bool, exclude: Vec<(String, Option<String>)>, transitive, artifact: Option<Artifact>| {
                    let new = Dependency { source_set: None, scope, bucket, only: only.map(Into::into), on, test_fixtures, exclude, transitive, artifact, from: b.at(i.at), via };
                    // A feature and the module may name the same thing; it counts once.
                    let same = |o: &Dependency| (o.scope, o.bucket, &o.only, &o.on, o.test_fixtures, &o.exclude, o.transitive, &o.artifact) == (new.scope, new.bucket, &new.only, &new.on, new.test_fixtures, &new.exclude, new.transitive, &new.artifact);
                    if !out.iter().any(same) {
                        out.push(new);
                    }
                };
                let r = match &i.val {
                    Val::One(v) => {
                        for on in self.notation(v, i.at) {
                            add(self, on, false, vec![], true, None);
                        }
                        continue;
                    }
                    Val::Rec(r) => See(r),
                    _ => continue,
                };
                match &*self.e.s.scopes[r.0.scope].name {
                    "Platform" => {
                        if let Some(l) = self.library(r, "platform") {
                            add(self, On::Platform(l), false, vec![], true, None);
                        }
                    }
                    "Files" => {
                        for f in self.texts(r, "files") {
                            add(self, On::File(f), false, vec![], true, None);
                        }
                    }
                    "TestFixtures" => {
                        let mut exclude = vec![];
                        for (x, e) in self.texts(r, "exclude").into_iter().zip(self.items(r, "exclude")) {
                            let (group, name) = x.split_once(':').map_or((x.as_str(), None), |(g, n)| (g, Some(n)));
                            if group.is_empty() || name.is_some_and(|n| n.is_empty() || n.contains(':')) {
                                self.error(e.at, format!("\"{x}\" does not name what to leave out"), "write \"group:name\", or \"group\" for all of a group");
                            }
                            exclude.push((group.to_string(), name.map(Into::into)));
                        }
                        let transitive = self.flag(r, "transitive");
                        let Some(Val::One(v)) = self.get(r, "testFixtures").map(|i| &i.val) else { continue };
                        for on in self.notation(v, i.at) {
                            add(self, on, true, exclude.clone(), transitive, None);
                        }
                    }
                    _ => {
                        let mut exclude = vec![];
                        for (x, e) in self.texts(r, "exclude").into_iter().zip(self.items(r, "exclude")) {
                            let (group, name) = x.split_once(':').map_or((x.as_str(), None), |(g, n)| (g, Some(n)));
                            if group.is_empty() || name.is_some_and(|n| n.is_empty() || n.contains(':')) {
                                self.error(e.at, format!("\"{x}\" does not name what to leave out"), "write \"group:name\", or \"group\" for all of a group");
                            }
                            exclude.push((group.to_string(), name.map(Into::into)));
                        }
                        let transitive = self.flag(r, "transitive");
                        let classifier = self.text(r, "classifier");
                        let extension = self.text(r, "artifactType");
                        if classifier.as_ref().is_some_and(|c| c.is_empty() || c.contains("..") ||
                            !c.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))) {
                            self.error(i.at, "invalid artifact classifier", "use a filename suffix such as tests");
                        }
                        if extension.as_deref().is_some_and(|e| !matches!(e, "aar" | "jar")) || classifier.is_some() && extension.is_none() {
                            self.error(i.at, "invalid artifact type", "set artifactType to aar or jar");
                        }
                        let artifact = extension.map(|extension| Artifact { extension, classifier });
                        let Some(Val::One(v)) = self.get(r, "library").map(|i| &i.val) else { continue };
                        for on in self.notation(v, i.at) {
                            if artifact.is_some() && !matches!(on, On::Library(_)) {
                                self.error(i.at, "artifactType requires an external library", "select a library by its coordinates");
                            }
                            add(self, on, false, exclude.clone(), transitive, artifact.clone());
                        }
                    }
                }
            }
        }
    }

    /// `dependencies` and `testDependencies` of a block.
    fn all_dependencies(&mut self, r: See<'e, 'a>, only: Option<&str>, via: Option<&'static str>, out: &mut Vec<Dependency>) {
        self.dependencies(r, "dependencies", Scope::Main, only, via, out);
        if let Some(t) = self.rec(r, "testDependencies") {
            self.dependencies(t, "unit", Scope::Unit, only, via, out);
            self.dependencies(t, "device", Scope::Device, only, via, out);
            self.dependencies(t, "fixtures", Scope::Fixtures, only, via, out);
        }
    }

    fn asset_pack(&mut self, m: &ModuleSource, r: See<'e, 'a>, preset: Option<&str>) -> Module {
        let pack = AssetPack { name: self.text(r, "packName").unwrap_or_default(), delivery: self.text(r, "deliveryType").unwrap_or_default() };
        let good = |n: &str| n.starts_with(|c: char| c.is_ascii_alphabetic()) && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if let Some(i) = self.get(r, "packName").filter(|_| !good(&pack.name)) {
            self.error(i.at, format!("'{}' cannot be the name of an asset pack", pack.name), "start with a letter, and use only letters, digits and '_'");
        }
        Module {
            steps: vec![],
            replace: vec![],
            path: m.path.clone(),
            dir: m.dir.clone(),
            file: m.doc.file.clone(),
            kind: ModuleKind::JvmLibrary,
            tests: None,
            fixtures_of: None,
            preset: preset.map(Into::into),
            java: 17,
            kotlin: Kotlin::default(),
            processor_options: vec![],
            dependencies: vec![],
            sources: vec![],
            testing: Testing::default(),
            lint: Lint::default(),
            android: None,
            features: Features { asset_pack: Some(pack), ..Features::default() },
        }
    }

    fn module(&mut self, m: &ModuleSource, rec: &'e Rec<'a>, preset: Option<&str>, project_name: &str, kotlin: &str, plugin: AndroidPlugin, target: Option<(Kmp, See<'e, 'a>)>) -> (Module, Option<Publishing>) {
        let r = self.see(rec);
        if &*self.e.s.scopes[rec.scope].block == "assetPack" { return (self.asset_pack(m, r, preset), None); }
        let kind = match &*self.e.s.scopes[rec.scope].block {
            "kmpLibrary" if target.as_ref().is_some_and(|(k,_)| k.target == "android") => ModuleKind::AndroidLibrary,
            "androidApplication" => ModuleKind::AndroidApplication,
            "androidLibrary" | "dynamicFeature" => ModuleKind::AndroidLibrary,
            "androidTest" => ModuleKind::AndroidTest,
            _ => ModuleKind::JvmLibrary,
        };
        let mut deps = vec![];
        self.all_dependencies(r, None, None, &mut deps);
        if let Some((k,_)) = &target {
            let graphs = [(Scope::Main, &k.hierarchy[0]), (Scope::Unit, &k.hierarchy[1])];
            for (scope, graph) in graphs.into_iter().chain(k.device_hierarchy.iter().map(|g| (Scope::Device, g))) {
                for name in &graph.sets {
                    // Deduplicate only within a set. Gradle orders declarations by
                    // their original configurations, including inherited sets.
                    let mut declared = vec![];
                    if Kmp::standard_set(name) {
                        for parent in [Some(r), self.rec(r, "sourceSets")].into_iter().flatten() {
                            self.dependencies(parent, name, scope, None, None, &mut declared);
                            if let Some(set) = self.rec(parent, name) {
                                self.dependencies(set, "dependencies", scope, None, None, &mut declared);
                            }
                        }
                    } else if let Some((_, item)) = self.map(r, "customSourceSets").find(|(n,_)| n == name) {
                        if let Val::Rec(set) = &item.val {
                            self.buckets(See(set), scope, None, None, &mut declared);
                            self.dependencies(See(set), "dependencies", scope, None, None, &mut declared);
                        }
                    }
                    for d in &mut declared { d.source_set = Some(name.clone()); }
                    deps.extend(declared);
                }
            }
        }
        let android = (kind != ModuleKind::JvmLibrary).then(|| self.android(target.as_ref().map_or(r, |t| t.1), kind, &m.path, project_name, &mut deps));
        let types = android.as_ref().map(|a| a.build_types.iter().map(|b| b.name.clone()).collect::<Vec<_>>());
        for e in &rec.exts {
            let before = deps.len();
            let (x, via): (_, &'static str) = (See(e), &self.e.s.scopes[e.scope].block);
            // Tools for the sources bring no libraries.
            if self.e.s.scopes[e.scope].props.iter().any(|p| &*p.name == "addLibraries") && self.flag(x, "addLibraries") {
                self.all_dependencies(x, None, Some(via), &mut deps);
                for (name, i) in self.map(x, "buildTypes") {
                    let Val::Rec(b) = &i.val else { continue };
                    if let Some(types) = types.as_ref().filter(|t| !t.contains(&name)) {
                        self.error(i.at, format!("there is no build type '{name}'{}", mean(&name, types)), "");
                    }
                    self.all_dependencies(See(b), Some(&name), Some(via), &mut deps);
                }
            }
            deps[before..].iter_mut().for_each(|d| d.from.order = order(e.at));
        }
        // Named by the module too, a library stands where the module names it.
        let named: Vec<_> = deps.iter().filter(|d| d.via.is_none()).map(|d| (d.scope, d.bucket, d.only.clone(), d.on.clone(), d.test_fixtures)).collect();
        deps.retain(|d| d.via.is_none() || !named.iter().any(|n| n.0 == d.scope && n.1 == d.bucket && n.2 == d.only && n.3 == d.on && n.4 == d.test_fixtures));
        // In the order of the files; what a feature brings stands where the feature does. Of two libraries with the same class or resource the first wins.
        deps.sort_by_key(|d| d.from.order);
        // Kotlin's own library comes with the compiler, unless the module names it.
        let stdlib = |d: &Dependency| matches!(&d.on, On::Library(l) if l.group == "org.jetbrains.kotlin" && l.name.starts_with("kotlin-stdlib"));
        if self.rec(r, "kotlin").is_none_or(|k| self.flag(k, "addStdlib")) && !deps.iter().any(|d| d.scope == Scope::Main && stdlib(d)) {
            let on = On::Library(Library { group: "org.jetbrains.kotlin".into(), name: "kotlin-stdlib".into(), version: Some(kotlin.into()) });
            let from = self.at(Origin { by: By::File, pos: self.doc.blocks[0].span.start });
            deps.push(Dependency { source_set: target.as_ref().map(|_| "commonMain".into()), scope: Scope::Main, bucket: Bucket::Api, only: None, on, test_fixtures: false, exclude: vec![], transitive: true, artifact: None, from, via: Some("kotlin") });
        }
        let features = self.features(rec, types.as_deref(), plugin);
        if features.native_code.is_none() && android.as_ref().is_some_and(|a| !a.prefab_publishing.is_empty()) {
            let at = self.get(r, "prefabPublishing").map_or(r.0.at, |i| i.at);
            self.error(at, format!("{} publishes C or C++ libraries, but has no native code", m.path), "add `nativeCode`, or remove `prefabPublishing`");
        }
        if let Some(x) = rec.ext(self.e.s, "dataBinding").filter(|_| kind == ModuleKind::AndroidTest) {
            self.error(x.at, "a module that only has tests cannot have data binding: it is for applications and libraries", "remove `dataBinding`");
        }
        let binding_kapt = self.rec(r, "kotlin").and_then(|k| self.rec(k, "kapt")).is_some()
            || deps.iter().any(|d| d.scope == Scope::Main && d.bucket == Bucket::Kapt);
        let mut bring = |via: &'static str, bucket, group: &str, name: &str, version: &str, at: &'e Rec<'a>| {
            let mut from = self.at(at.at);
            from.order = order(at.at);
            let on = On::Library(Library { group: group.into(), name: name.into(), version: Some(version.into()) });
            // A declaration for just one variant cannot supply the others.
            if self.flag(See(at), "addLibraries") && !deps.iter().any(|d| d.only.is_none() && !d.test_fixtures && (d.scope, d.bucket, &d.on) == (Scope::Main, bucket, &on)) {
                deps.push(Dependency { source_set: None, scope: Scope::Main, bucket, only: None, on, test_fixtures: false, exclude: vec![], transitive: true, artifact: None, from, via: Some(via) });
            }
        };
        if let (Some(v), Some(x)) = (&features.view_binding, rec.ext(self.e.s, "viewBinding")) {
            bring("viewBinding", Bucket::Api, "androidx.databinding", "viewbinding", v, x);
        }
        if let (Some(b), Some(x)) = (&features.data_binding, rec.ext(self.e.s, "dataBinding")) {
            let group = "androidx.databinding";
            bring("dataBinding", Bucket::Api, group, "databinding-common", &b.version, x);
            bring("dataBinding", if binding_kapt { Bucket::Kapt } else { Bucket::AnnotationProcessor }, group, "databinding-compiler", &b.version, x);
            if b.default_adapters {
                for name in ["databinding-runtime", "databinding-adapters"] {
                    bring("dataBinding", Bucket::Api, group, name, &b.version, x);
                }
            }
            if b.ktx {
                bring("dataBinding", Bucket::Api, group, "databinding-ktx", &b.version, x);
            }
        }
        if let (Some(m), Some(x)) = (&features.metro, rec.ext(self.e.s, "metro")) {
            bring("metro", Bucket::Implementation, "dev.zacsweers.metro", "runtime", &m.version, x);
        }
        if self.rec(r, "kotlin").is_some_and(|k| self.flag(k, "stdlibAfterBinding")) {
            deps.sort_by_key(|d| d.scope == Scope::Main && d.bucket == Bucket::Api && stdlib(d));
        }
        // The APK with a library's tests runs its bindings, and so do tests on this computer that have resources: there, too, the annotation processor makes what is missing.
        if let (Some(b), Some(x), ModuleKind::AndroidLibrary) = (&features.data_binding, rec.ext(self.e.s, "dataBinding"), kind) {
            let resources = self.rec(r, "testing").and_then(|t| self.rec(t, "unit")).is_some_and(|u| self.flag(u, "includeAndroidResources"));
            let mut from = self.at(x.at);
            from.order = order(x.at);
            for scope in [Scope::Device, Scope::Unit].into_iter().filter(|s| self.flag(See(x), "addLibraries") && (*s == Scope::Device || resources)) {
                let on = On::Library(Library { group: "androidx.databinding".into(), name: "databinding-compiler".into(), version: Some(b.version.clone()) });
                let bucket = if binding_kapt && scope == Scope::Unit { Bucket::Kapt } else { Bucket::AnnotationProcessor };
                if !deps.iter().any(|d| d.only.is_none() && !d.test_fixtures && (d.scope, d.bucket, &d.on) == (scope, bucket, &on)) {
                    deps.push(Dependency { source_set: None, scope, bucket, only: None, on, test_fixtures: false, exclude: vec![], transitive: true, artifact: None, from: from.clone(), via: Some("dataBinding") });
                }
            }
        }
        if kind == ModuleKind::JvmLibrary {
            let item = ["testing", "testDependencies"].into_iter().find_map(|p| self.rec(r, p).and_then(|t| self.get(t, "device")));
            if let Some(i) = item {
                self.error(i.at, format!("{} has no Android, so it has no tests on a device", m.path), "move this to `unit`, or put it into a rule for androidLibrary");
            }
        }
        let mut kotlin = self.rec(r, "kotlin").map_or_else(Kotlin::default, |k| Kotlin {
            kmp: None,
            kapt: self.rec(k, "kapt").map(|a| Kapt {
                arguments: self.map(a, "arguments").filter_map(|(key, item)| Some((key, text_of(item)?))).collect(),
                javac_options: self.map(a, "javacOptions").filter_map(|(key, item)| Some((key, text_of(item)?))).collect(),
                correct_error_types: self.flag(a, "correctErrorTypes"),
                use_build_cache: self.flag(a, "useBuildCache"),
            }),
            module_name: self.text(k, "moduleName"),
            opt_in: self.texts(k, "optIn"),
            arguments: self.texts(k, "compilerArguments"),
            warnings_as_errors: self.switch(k, "warningsAsErrors"),
        });
        if let Some(a) = self.rec(r, "kotlin").and_then(|k| self.rec(k, "kapt")) {
            for (key, item) in self.map(a, "javacOptions").collect::<Vec<_>>() {
                let safe = text_of(item).is_some_and(|v| match key.as_str() {
                    "-Xmaxerrs" | "-Xmaxwarns" => v.bytes().all(|b| b.is_ascii_digit()) && v.parse::<i32>().is_ok(),
                    "-encoding" => v.eq_ignore_ascii_case("UTF-8"),
                    "-parameters" | "-Werror" | "-nowarn" | "-deprecation" | "-implicit:none"
                    | "-Xdiags:compact" | "-Xdiags:verbose" | "-Xlint" | "-Xlint:all" | "-Xlint:none"
                    | "-Xlint:processing" | "-Xlint:-processing" | "-Xlint:deprecation" | "-Xlint:unchecked" => v.is_empty(),
                    _ => false,
                });
                if !safe {
                    self.error(item.at, "unsupported kapt javacOptions", "use diagnostic limits, UTF-8 or a supported javac flag with an empty value (see KAPT.md)");
                }
            }
            for (key, item) in self.map(a, "arguments").collect::<Vec<_>>() {
                if key.is_empty() || key.contains('=') || key == "kapt.kotlin.generated" || features.data_binding.is_some() && key.starts_with("android.databinding.") {
                    self.error(item.at, "invalid or reserved kapt argument", "use an annotation processor option name without -A or =");
                }
            }
        }
        if m.path == ":" && kotlin.module_name.is_none() {
            kotlin.module_name = Some(if project_name.is_empty() { "root".into() } else { project_name.into() });
        }
        let java = target.as_ref().filter(|t| t.0.target == "jvm").and_then(|t| self.int(t.1, "java")).or_else(|| self.int(r, "java")).unwrap_or_default();
        let device_runner = target.as_ref().filter(|t| t.0.device_test)
            .and_then(|t| self.text(t.1, "deviceRunner"));
        // Gradle names each target's compilation by itself; the native ones follow other rules.
        if let Some(name) = target.as_ref().filter(|t| matches!(t.0.target, "jvm" | "android")).and_then(|t| self.text(t.1, "moduleName")) {
            kotlin.module_name = Some(name);
        }
        let target_tests = target.as_ref().filter(|t| t.0.target == "jvm").and_then(|t| self.rec(t.1, "tests"));
        kotlin.kmp = target.map(|t| t.0);
        let publishing = self.rec(r, "publishing").map(|p| {
            let check_coord = |b: &mut Self, name: &str| -> Option<String> {
                let val = b.text(p, name)?;
                let bad = val.is_empty()
                    || val.contains("..")
                    || val.contains(['/', '\\', ':', '\0'])
                    || val.chars().any(|c| c.is_whitespace())
                    || !val.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
                    || (name == "group" && val.split('.').any(str::is_empty));
                if bad {
                    if let Some(i) = b.get(p, name) {
                        b.error(i.at, format!("invalid publishing {name} \"{val}\""), "use a valid Maven coordinate such as \"com.example\"");
                    }
                }
                Some(val)
            };
            let group = check_coord(self, "group");
            let artifact = check_coord(self, "artifact");
            let version = check_coord(self, "version");
            Publishing { group, artifact, version }
        });
        let lint = match self.rec(r, "lint") {
            Some(l) => Lint {
                baseline: self.text(l, "baseline"),
                lint_config: self.text(l, "lintConfig"),
                check_release_builds: self.flag(l, "checkReleaseBuilds"),
                warnings_as_errors: self.flag(l, "warningsAsErrors"),
                allow_errors: self.flag(l, "allowErrors"),
                check_all_warnings: self.flag(l, "checkAllWarnings"),
                ignore_warnings: self.flag(l, "ignoreWarnings"),
                xml_report: self.flag(l, "xmlReport"),
                sarif_report: self.flag(l, "sarifReport"),
                check_dependencies: self.flag(l, "checkDependencies"),
                ignore_test_sources: self.flag(l, "ignoreTestSources"),
                disable: self.texts(l, "disable"),
                enable: self.texts(l, "enable"),
                check_only: self.texts(l, "checkOnly"),
                fatal: self.texts(l, "fatal"),
                error: self.texts(l, "error"),
                warning: self.texts(l, "warning"),
                informational: self.texts(l, "informational"),
                checks: self.notations(l, "checks"),
                publish: self.module_in(l, "publish"),
            },
            None => Lint::default(),
        };
        let mut testing = self.testing(r);
        if let Some(u) = target_tests {
            testing.jvm_environments.clear();
            self.unit_tests(u, &mut testing);
        }
        if let Some(runner) = device_runner { testing.runner = Some(runner); }
        if kind == ModuleKind::JvmLibrary && testing.fixtures.as_ref().is_some_and(|f| f.android_resources) {
            if let Some(i) = self.rec(r, "testing").and_then(|t| self.rec(t, "fixtures")).and_then(|f| self.get(f, "androidResources")) {
                self.error(i.at, format!("{} has no Android, so testFixtures cannot have androidResources", m.path), "remove `androidResources` or make it an androidLibrary");
            }
        }
        if features.data_binding.is_some() && testing.fixtures.as_ref().is_some_and(|f| f.android_resources) {
            if let Some(i) = self.rec(r, "testing").and_then(|t| self.rec(t, "fixtures")).and_then(|f| self.get(f, "androidResources")) {
                self.error(i.at, format!("{} has data binding, and Tandoor does not have it for test fixtures with Android resources", m.path), "remove `androidResources`, or move the layouts of the fixtures to a library");
            }
        }
        (Module {
            steps: self.build_steps(r, kind),
            replace: self.replace(r),
            path: m.path.clone(),
            dir: m.dir.clone(),
            file: m.doc.file.clone(),
            kind,
            tests: None,
            fixtures_of: None,
            preset: preset.map(Into::into),
            java,
            kotlin,
            processor_options: self.map(r, "processorOptions").filter_map(|(k, v)| Some((k, text_of(v)?))).collect(),
            dependencies: deps,
            sources: self.map(r, "sources").filter_map(|(k, i)| if let Val::Rec(x) = &i.val { Some((k, See(x))) } else { None }).map(|(k, x)| (k, ["kotlin", "resources", "assets", "res", "jniLibs", "aidl", "baselineProfiles"].into_iter().flat_map(|w| self.texts(x, w).into_iter().map(move |d| (w, d))).collect())).collect(),
            testing,
            lint,
            android,
            features,
        }, publishing)
    }

    fn prefab_publishing(&mut self, r: See<'e, 'a>) -> Vec<PrefabModule> {
        // They become folders in the AAR and names in CMake files and makefiles.
        let fine = |n: &str| !matches!(n, "" | "." | "..") && n.chars().all(|c| c.is_ascii_alphanumeric() || "_-.+".contains(c));
        let mut all: Vec<PrefabModule> = vec![];
        for (name, i) in self.map(r, "prefabPublishing").collect::<Vec<_>>() {
            let Val::Rec(x) = &i.val else { continue };
            let x = See(x);
            let library_name = self.text(x, "libraryName");
            for bad in [Some(&name), library_name.as_ref()].into_iter().flatten().filter(|n| !fine(n)) {
                self.error(i.at, format!("\"{bad}\" is not a name that Prefab can use"), "use letters, digits, '_', '-', '.' and '+'");
            }
            all.push(PrefabModule { name, headers: self.text(x, "headers"), library_name, header_only: self.flag(x, "headerOnly"), export_libraries: self.texts(x, "exportLibraries") });
        }
        for m in &all {
            if let Some(gone) = m.export_libraries.iter().filter_map(|e| e.strip_prefix(':')).find(|e| !all.iter().any(|o| o.name == *e)) {
                let at = self.get(r, "prefabPublishing").map_or(r.0.at, |i| i.at);
                self.error(at, format!("\"{}\" exports \":{gone}\", which prefabPublishing does not have{}", m.name, mean(gone, all.iter().map(|m| m.name.as_str()))), "");
            }
        }
        all
    }

    fn build_steps(&mut self, r: See<'e, 'a>, kind: ModuleKind) -> Vec<BuildStep> {
        let mut steps = vec![];
        let mut seen = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        for (name, i) in self.map(r, "steps") {
            let Val::Rec(rec) = &i.val else { continue };
            let x = See(rec);
            let step = BuildStep {
                cache: self.flag(x, "cache"),
                name, tool: self.text(x, "tool").unwrap_or_default(),
                sha256: self.text(x, "sha256").unwrap_or_default(),
                attach: self.text(x, "attach").unwrap_or_default(),
                inputs: self.texts(x, "inputs"), args: self.texts(x, "args"), outputs: self.texts(x, "outputs"),
            };
            let valid = |s: &str| !s.contains(['\\', '\0']) && s.split('/').all(|p| !matches!(p, "" | "." | ".." | ".tandoor" | ".git"));
            let mut bad = |msg: &str| self.error(i.at, format!("step '{}': {msg}", step.name), "");
            if step.name.is_empty() || !step.name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) || !names.insert(step.name.to_ascii_lowercase()) {
                bad("use a unique name with letters, digits, hyphens or underscores");
            }
            if !valid(&step.tool) || step.inputs.iter().any(|p| !valid(p)) {
                bad("tool and inputs must be module-relative paths without parent components");
            }
            if step.sha256.len() != 64 || !step.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                bad("pin the tool with 64 lowercase SHA-256 hex digits");
            }
            let attach = step.attach.as_str();
            match attach {
                "generatedSources" | "classes" => (),
                "generatedAssets" | "generatedResources" if kind != ModuleKind::JvmLibrary => (),
                "apkCheck" if kind == ModuleKind::AndroidApplication => (),
                _ => bad("invalid attachment for this module, see generatedSources, generatedResources, generatedAssets, classes or apkCheck"),
            }
            if (attach == "apkCheck") != step.outputs.is_empty() {
                bad("generators require outputs and apkCheck must have none");
            }
            if attach == "apkCheck" && step.cache {
                bad("apkCheck cannot share results between builds");
            }
            for path in &step.outputs {
                if !valid(path) || path.split('/').any(|p| p.starts_with('.')) ||
                    !seen.insert((attach.to_owned(), path.to_lowercase())) {
                    bad("use unique, non-hidden relative output files");
                }
                if attach == "generatedSources" && !path.ends_with(".kt") && !path.ends_with(".java") {
                    bad("generatedSources outputs must be .kt or .java files");
                }
                if attach == "classes" && !path.ends_with(".class") {
                    bad("classes outputs must be .class files");
                }
            }
            steps.push(step);
        }
        steps
    }

    fn unit_tests(&mut self, u: See<'e, 'a>, t: &mut Testing) {
        t.kotlin_test_without_framework = self.flag(u, "kotlinTestWithoutFramework");
        t.separate_kapt = self.flag(u, "separateKapt");
        t.separate_ksp = self.flag(u, "separateKsp");
        for (key, item) in self.map(u, "jvmEnvironments") {
            let Some(value) = text_of(item) else { continue };
            if key.split(':').count() != 2 || key.split(':').any(str::is_empty)
                || !matches!(value.as_str(), "android" | "standard-jvm") {
                self.error(item.at, "invalid JVM environment constraint", "use group:name and android or standard-jvm");
            } else { t.jvm_environments.push((key, value)); }
        }
        t.include_classes = self.texts(u, "includeClasses");
        t.exclude_classes = self.texts(u, "excludeClasses");
        t.include_tests = self.texts(u, "includeTests");
        t.exclude_tests = self.texts(u, "excludeTests");
        t.include_tags = self.texts(u, "includeTags");
        t.exclude_tags = self.texts(u, "excludeTags");
        t.include_categories = self.texts(u, "includeCategories");
        t.exclude_categories = self.texts(u, "excludeCategories");
        t.include_android_resources = self.flag(u, "includeAndroidResources");
        t.junit_platform = self.flag(u, "junitPlatform");
        if let Some(n) = self.int(u, "forkEvery") {
            match usize::try_from(n) {
                Ok(n) => t.fork_every = n,
                Err(_) => self.error(self.get(u, "forkEvery").unwrap().at, "forkEvery must be non-negative", "use zero for one JVM per module"),
            }
        }
        if let Some(n) = self.int(u, "parallelForks") {
            match usize::try_from(n) {
                Ok(n) if n <= 64 => t.parallel_forks = n,
                _ => self.error(self.get(u, "parallelForks").unwrap().at, "parallelForks must be between 0 and 64", "use the number of cores that the tests may keep busy"),
            }
        }
        t.return_default_values = self.flag(u, "returnDefaultValues");
        t.heap = self.text(u, "heap");
        t.jvm_arguments = self.texts(u, "jvmArguments");
        t.system_properties = self.map(u, "systemProperties").filter_map(|(k, v)| Some((k, text_of(v)?))).collect();
    }

    fn testing(&mut self, r: See<'e, 'a>) -> Testing {
        let mut t = Testing::default();
        let Some(r) = self.rec(r, "testing") else { return t };
        t.target_sdk = self.int(r, "targetSdk");
        if let Some(u) = self.rec(r, "unit") { self.unit_tests(u, &mut t); }
        if let Some(f) = self.rec(r, "fixtures") {
            t.fixtures = Some(Fixtures {
                enabled: self.flag(f, "enabled"),
                android_resources: self.flag(f, "androidResources"),
            });
        }
        if let Some(d) = self.rec(r, "device") {
            t.runner = self.text(d, "runner");
            t.test_id = self.text(d, "applicationId");
            t.test_namespace = self.text(d, "namespace");
            t.runner_arguments = self.text_map(d, "runnerArguments");
            for i in self.items(d, "helpers") {
                match &i.val {
                    Val::One(v) => t.helpers.extend(self.notation(v, i.at)),
                    Val::Rec(r) => t.helpers.extend(self.texts(See(r), "files").into_iter().map(On::File)),
                    _ => {}
                }
            }
            t.animations_disabled = self.flag(d, "animationsDisabled");
            t.orchestrator = self.flag(d, "orchestrator");
            for (name, i) in self.map(d, "managedDevices") {
                let Val::Rec(m) = &i.val else { continue };
                let m = See(m);
                t.managed_devices.push(ManagedDevice {
                    name,
                    device: self.text(m, "device").unwrap_or_default(),
                    api_level: self.int(m, "apiLevel").unwrap_or_default(),
                    image: self.text(m, "image").unwrap_or_default(),
                });
            }
        }
        t
    }

    fn placeholders(&mut self, r: See<'e, 'a>) -> Vec<Placeholder> {
        self.text_map(r, "manifestPlaceholders")
    }

    fn text_map(&mut self, r: See<'e, 'a>, field: &str) -> Vec<Placeholder> {
        self.map(r, field).filter_map(|(name, i)| Some((name, match &i.val { Val::One(_) => Given::Here(text_of(i)?), _ => Given::From(self.source(i)?) }))).collect()
    }

    fn generated_assets(&mut self, r: See<'e, 'a>) -> Vec<(String, AssetCopy)> {
        let mut out = vec![];
        for (name, i) in self.map(r, "generatedAssets") {
            let Val::Rec(rec) = &i.val else { continue };
            let x = See(rec);
            if name.is_empty() || name.contains(['/', '\\', '\0']) || matches!(name.as_str(), "." | "..") {
                self.error(i.at, format!("invalid generatedAssets name '{name}'"), "use a simple name without path separators");
                continue;
            }
            let has_from = self.get(x, "from").is_some();
            let has_from_list = self.get(x, "fromList").is_some();
            let has_from_property = self.get(x, "fromProperty").is_some();
            if !has_from && !has_from_list && !has_from_property {
                self.error(i.at, format!("generatedAssets '{name}' must specify 'from', 'fromList' or 'fromProperty'"), "add `from [\"...\"]`, `fromList { property \"...\", otherwise \"\" }` or `fromProperty \"...\"`");
                continue;
            }
            let from = self.items(x, "from").iter().filter_map(|item| match &item.val {
                Val::One(_) => Some(Given::Here(text_of(item)?)),
                _ => Some(Given::From(self.source(item)?)),
            }).collect();
            let from_list = self.given_text(x, "fromList");
            let into = self.text(x, "into").unwrap_or_default();
            if into.starts_with('/') || into.contains(['\\', '\0']) || into.split('/').any(|p| p == ".." || p == ".") {
                let at = self.get(x, "into").map_or(i.at, |f| f.at);
                self.error(at, format!("generatedAssets '{name}' has invalid 'into' path '{into}'"), "use a relative folder inside assets/ without '..'");
                continue;
            }
            let include = self.texts(x, "include");
            let exclude = self.texts(x, "exclude");
            if include.iter().chain(&exclude).any(|p| p.is_empty() || p.contains('\0')) {
                self.error(i.at, format!("generatedAssets '{name}' has an empty or invalid glob pattern"), "");
                continue;
            }
            let flatten = self.flag(x, "flatten");
            let source_dir = self.text(x, "sourceDir");
            let from_property = self.text(x, "fromProperty");
            if let Some(dir) = &source_dir {
                if dir.contains(['\\', '\0', ':']) || dir.split('/').any(|p| matches!(p, "" | "." | ".." | ".tandoor" | "build")) {
                    self.error(i.at, format!("generatedAssets '{name}' has invalid sourceDir"), "use a module-relative source folder without '..' or build outputs");
                }
                if from_list.is_none() || has_from || has_from_property || !include.is_empty() || !exclude.is_empty() || flatten {
                    self.error(i.at, format!("generatedAssets '{name}' requires fromList alone with sourceDir"), "remove from, fromProperty, filters and flatten");
                }
            }
            if let Some(prop) = &from_property {
                if prop.is_empty() || !prop.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
                    let at = self.get(x, "fromProperty").map_or(i.at, |f| f.at);
                    self.error(at, format!("generatedAssets '{name}' has invalid fromProperty"), "use a plain Gradle property name");
                }
                if has_from || has_from_list || source_dir.is_some() || !include.is_empty() || !exclude.is_empty() || flatten {
                    self.error(i.at, format!("generatedAssets '{name}' requires fromProperty alone"), "remove from, fromList, sourceDir, filters and flatten");
                }
            }
            out.push((name, AssetCopy { from, from_list, source_dir, from_property, into: into.trim_end_matches('/').into(), include, exclude, flatten }));
        }
        out
    }

    fn constants(&mut self, r: See<'e, 'a>) -> Vec<Constant> {
        let mut out = vec![];
        for (name, i) in self.map(r, "buildConfig") {
            let (java_type, value) = match &i.val {
                Val::One(v) => {
                    let ty = match v.kind {
                        Kind::Bool(_) => "boolean",
                        Kind::Int(n) if i32::try_from(n).is_err() => "long",
                        Kind::Int(_) => "int",
                        _ => "String",
                    };
                    (ty.to_string(), ConstantValue::Plain(Given::Here(plain(v))))
                }
                Val::Rec(rec) if &*self.e.s.scopes[rec.scope].name == "JavaConstant" => {
                    (self.text(See(rec), "type").unwrap_or_default(), ConstantValue::Java(self.text(See(rec), "value").unwrap_or_default()))
                }
                Val::Rec(rec) if &*self.e.s.scopes[rec.scope].name == "AssetNames" => {
                    ("String".into(), ConstantValue::AssetNames(self.text(See(rec), "assetNames").unwrap_or_default()))
                }
                Val::Rec(rec) if &*self.e.s.scopes[rec.scope].name == "GitConstant" => {
                    let short = self.int(See(rec), "short");
                    let field = match (self.text(See(rec), "git").as_deref(), short) {
                        (Some("branch"), None) => GitField::Branch,
                        (Some("revision"), None) => GitField::Revision(None),
                        (Some("revision"), Some(n @ 4..=40)) => GitField::Revision(Some(n as u8)),
                        _ => {
                            self.error(i.at, "short requires a Git revision and a length from 4 to 40", "");
                            continue;
                        }
                    };
                    ("String".into(), ConstantValue::Git(field))
                }
                Val::Rec(rec) => {
                    let Some(source) = self.source(i) else { continue };
                    // The type follows from what stands in for a missing value; without that it is text.
                    let ty = match self.one(See(rec), "otherwise") {
                        Some(Kind::Bool(_)) => "boolean",
                        Some(Kind::Int(_)) => "int",
                        _ => "String",
                    };
                    (ty.to_string(), ConstantValue::Plain(Given::From(source)))
                }
                _ => continue,
            };
            out.push(Constant { name, java_type, value });
        }
        out
    }

    fn android(&mut self, r: See<'e, 'a>, kind: ModuleKind, path: &str, project_name: &str, deps: &mut Vec<Dependency>) -> Android {
        let minor = self.int(r, "compileSdkMinor");
        if minor.is_some_and(|n| n < 0) {
            self.error(self.get(r, "compileSdkMinor").unwrap().at, "compileSdkMinor must be nonnegative", "");
        }
        let mut a = Android {
            android_resources: !matches!(&*self.e.s.scopes[r.0.scope].name, "KmpAndroid" | "AndroidLibrary") || self.flag(r, "androidResources"),
            compile_sdk_minor: minor.filter(|n| *n > 0),
            namespace: self.text(r, "namespace").unwrap_or_default(),
            compile_sdk: self.int(r, "compileSdk").unwrap_or_default(),
            min_sdk: self.int(r, "minSdk").unwrap_or_default(),
            target_sdk: self.int(r, "targetSdk"),
            desugaring: self.desugaring(r),
            placeholders: self.placeholders(r),
            res_values: self.text_map(r, "resValues"),
            generated_assets: self.generated_assets(r),
            build_config: self.get(r, "buildConfig").is_some().then(|| self.constants(r)),
            ..Android::default()
        };
        if let Some(res) = self.text(r, "aboutLibrariesResource") {
            let valid = res.strip_prefix("raw/").and_then(|s| s.strip_suffix(".json")).is_some_and(|stem| {
                !stem.is_empty()
                    && stem.as_bytes()[0].is_ascii_lowercase()
                    && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            });
            if !valid {
                let at = self.get(r, "aboutLibrariesResource").map_or(r.0.at, |i| i.at);
                self.error(at, "invalid aboutLibrariesResource", "use a raw JSON resource path such as \"raw/aboutlibraries.json\"");
            } else if !a.android_resources {
                let at = self.get(r, "aboutLibrariesResource").map_or(r.0.at, |i| i.at);
                self.error(at, "aboutLibrariesResource requires androidResources true", "enable androidResources on this Android target");
            } else if !matches!(kind, ModuleKind::AndroidApplication | ModuleKind::AndroidLibrary) {
                let at = self.get(r, "aboutLibrariesResource").map_or(r.0.at, |i| i.at);
                self.error(at, "aboutLibrariesResource is only supported on Android applications and libraries", "");
            } else {
                a.about_libraries_resource = Some(res);
            }
        }
        for (name, i) in self.map(r, "flavors") {
            let Val::Rec(f) = &i.val else { continue };
            let f = See(f);
            let Some(dimension) = self.text(f, "dimension") else {
                self.error(i.at, format!("flavor '{name}' has no dimension"), "write for example `dimension :contentType`");
                continue;
            };
            self.all_dependencies(f, Some(&name), None, deps);
            a.flavors.push(Flavor {
                abi_filters: self.texts(f, "abiFilters"),
                test_id: self.text(f, "testApplicationId"),
                test_runner: self.text(f, "testRunner"),
                runner_arguments: self.text_map(f, "runnerArguments"),
                application_id: self.text(f, "applicationId"),
                target_sdk: self.int(f, "targetSdk"),
                version_code: self.given(f, "versionCode", |k| if let Kind::Int(i) = k { Some(*i) } else { None }),
                version_name: self.given_text(f, "versionName"),
                signing: self.text(f, "signing"),
                dimension,
                application_id_suffix: self.text(f, "applicationIdSuffix"),
                version_name_suffix: self.text(f, "versionNameSuffix"),
                min_sdk: self.int(f, "minSdk"),
                build_config: self.constants(f),
                placeholders: self.placeholders(f),
                res_values: self.text_map(f, "resValues"),
                generated_assets: self.generated_assets(f),
                keep_rules: self.items(f, "keepRules").iter().filter_map(keep_rules).collect(),
                consumer_keep_rules: self.texts(f, "consumerKeepRules"),
                name,
            });
        }
        a.build_types = self.build_types(r, deps);
        if kind != ModuleKind::AndroidApplication && a.build_types.iter().any(|b| b.profileable == Some(true)) {
            self.error(r.0.at, "profileable requires an Android application", "");
        }
        for (name, item) in self.map(r, "variants") {
            if !a.variants().iter().any(|v| v.name == name) {
                self.error(item.at, format!("no such variant '{name}'"), "");
            } else if let Val::Rec(block) = &item.val {
                self.all_dependencies(See(block), Some(&name), None, deps);
            }
        }
        for (name, i) in self.map(r, "missingDimensions") {
            if let Val::List { items, .. } = &i.val {
                a.missing_dimensions.push((name, items.iter().filter_map(text_of).collect()));
            }
        }
        if let Some(p) = self.rec(r, "packaging") {
            a.packaging.no_compress = self.texts(p, "noCompress");
            a.packaging.locales = self.texts(p, "locales");
            a.packaging.generate_locale_config = self.flag(p, "generateLocaleConfig");
            a.packaging.default_locale = self.text(p, "defaultLocale");
            if kind != ModuleKind::AndroidApplication && (a.packaging.generate_locale_config || a.packaging.default_locale.is_some()) {
                let at = self.get(p, "generateLocaleConfig").or_else(|| self.get(p, "defaultLocale")).map_or(p.0.at, |i| i.at);
                self.error(at, "generateLocaleConfig is only supported on androidApplication", "move it to the application module");
            }
            if let Some(locale) = &a.packaging.default_locale {
                let at = self.get(p, "defaultLocale").map_or(p.0.at, |i| i.at);
                if !a.packaging.generate_locale_config {
                    self.error(at, "defaultLocale requires generateLocaleConfig true", "set `generateLocaleConfig true` in packaging");
                } else if !valid_bcp47_locale(locale) {
                    self.error(at, format!("invalid defaultLocale '{locale}'"), "use a BCP-47 locale tag such as \"en-US\" or \"zh-Hans\"");
                }
            }
            if let Some(x) = self.rec(p, "resources") {
                a.packaging.resource_excludes = self.texts(x, "exclude");
                a.packaging.resource_pick_first = self.texts(x, "pickFirst");
                a.packaging.resource_merge = self.texts(x, "merge");
            }
            if let Some(x) = self.rec(p, "nativeLibraries") {
                a.packaging.ndk = self.text(x, "ndk");
                a.packaging.keep_debug_symbols = self.texts(x, "keepDebugSymbols");
                a.packaging.abi_filters = self.texts(x, "abiFilters");
                a.packaging.native_excludes = self.texts(x, "exclude");
                a.packaging.native_pick_first = self.texts(x, "pickFirst");
                a.packaging.compress_native = self.flag(x, "compressed");
            }
            if let Some(x) = self.rec(p, "dex") {
                a.packaging.compress_dex = match self.one(x, "compressed") {
                    Some(Kind::Bool(b)) => Some(*b),
                    _ => None,
                };
            }
        }
        if let Some(b) = self.rec(r, "bundle") {
            let on = |name| if let Some(Kind::Bool(v)) = self.one(b, name) { Some(*v) } else { None };
            a.bundle = Bundle { split_abi: on("splitAbi"), split_density: on("splitDensity"), split_language: on("splitLanguage"), archive: on("archive"), libraries: on("libraries") };
        }
        for (name, i) in self.map(r, "signing") {
            let Val::Rec(k) = &i.val else { continue };
            let k = See(k);
            let get = |n| self.given_text(k, n).unwrap_or(Given::Here(String::new()));
            a.signing.push(SigningKey { store_file: get("storeFile"), store_password: get("storePassword"), key_alias: get("keyAlias"), key_password: get("keyPassword"), name });
        }
        for f in &a.flavors {
            if let Some(k) = f.signing.as_ref().filter(|k| *k != "debug" && !a.signing.iter().any(|s| s.name == **k)) {
                self.error(r.0.at, format!("flavor '{}' names an unknown signing key ':{k}'", f.name), "");
            }
        }
        for b in &a.build_types {
            if let Some(k) = b.signing.as_ref().filter(|k| *k != "debug" && !a.signing.iter().any(|s| s.name == **k)) {
                let names = a.signing.iter().map(|s| s.name.as_str()).chain(["debug"]);
                let at = self.get(r, "buildTypes").map_or(r.0.at, |i| i.at);
                let m = format!("build type '{}' is signed with ':{k}', which 'signing' does not have{}", b.name, mean(k, names));
                self.error(at, m, "");
            }
        }
        match kind {
            ModuleKind::AndroidApplication => {
                a.debug_keystore = self.text(r, "debugKeystore");
                if let Some(file) = self.text(r, "licenseeAsset") {
                    let valid = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                    if !file.strip_suffix(".json").is_some_and(|stem| stem.split('/').all(valid)) {
                        self.error(r.0.at, "invalid licenseeAsset", "use a relative JSON asset path");
                    }
                    a.licensee_asset = Some(file);
                }
                if a.debug_keystore.is_some() && a.signing.iter().any(|k| k.name == "debug") {
                    self.error(r.0.at, "debugKeystore and signing both define the debug key", "choose one");
                }
                if let Some(s) = self.rec(r, "splits") {
                    if let Some(abi) = self.rec(s, "abi") {
                        let enable = self.flag(abi, "enable");
                        let include = self.texts(abi, "include");
                        let exclude = self.texts(abi, "exclude");
                        let universal_apk = self.flag(abi, "universalApk");
                        for (field, items) in [("include", self.items(abi, "include")), ("exclude", self.items(abi, "exclude"))] {
                            for item in items {
                                if let Some(val) = text_of(item) {
                                    if !ALLOWED_SPLIT_ABIS.contains(&val.as_str()) {
                                        self.error(item.at, format!("unknown ABI '{val}' in splits.abi.{field}"), "use Android ABI tags such as arm64-v8a, armeabi-v7a, x86 or x86_64");
                                    }
                                }
                            }
                        }
                        a.splits.abi = AbiSplits { enable, include, exclude, universal_apk, ..Default::default() };
                        let targets = a.splits.abi.abis();
                        for (name, item) in self.map(abi, "versionCodeOffsets") {
                            if !targets.contains(&name) {
                                self.error(item.at, format!("no enabled ABI split for '{name}'"), "name an ABI included by splits.abi");
                            }
                            if let Val::One(Value { kind: Kind::Int(offset), .. }) = &item.val {
                                match i32::try_from(*offset) {
                                    Ok(n) if n > 0 => { a.splits.abi.version_code_offsets.insert(name, n); }
                                    _ => self.error(item.at, "invalid versionCode offset", "use a positive 32-bit integer"),
                                }
                            }
                        }
                        for (name, item) in self.map(abi, "versionNames") {
                            if !targets.contains(&name) { self.error(item.at, format!("no enabled ABI split for '{name}'"), "name an ABI included by splits.abi"); }
                            if let Some(value) = text_of(item) { a.splits.abi.version_names.insert(name, value); }
                        }
                        if a.splits.abi.enable {
                            if targets.is_empty() && !a.splits.abi.universal_apk {
                                self.error(abi.0.at, "splits.abi is enabled with no ABIs and universalApk false", "include at least one ABI or set `universalApk true`");
                            }
                            if !a.splits.abi.accepts_filters(&a.packaging.abi_filters) {
                                self.error(abi.0.at, "splits.abi cannot be combined with these packaging.nativeLibraries.abiFilters", "remove abiFilters or use universalApk true with filters matching the split ABIs");
                            }
                        }
                    }
                    if let Some(d) = self.rec(s, "density") {
                        let density = &mut a.splits.density;
                        density.enable = self.flag(d, "enable");
                        density.universal_apk = self.flag(d, "universalApk");
                        density.include = self.texts(d, "include");
                        density.exclude = self.texts(d, "exclude");
                        density.compatible_screens = self.texts(d, "compatibleScreens");
                        for value in density.include.iter().chain(&density.exclude) {
                            if !DEFAULT_DENSITIES.contains(&value.as_str()) && value != "tvdpi" {
                                self.error(d.0.at, format!("unknown density '{value}'"), "use a screen density such as mdpi or xxhdpi");
                            }
                        }
                        for size in &density.compatible_screens {
                            if !matches!(size.as_str(), "small" | "normal" | "large" | "xlarge") {
                                self.error(d.0.at, format!("unknown compatible screen size '{size}'"), "use small, normal, large or xlarge");
                            }
                        }
                        let targets = density.densities();
                        if density.enable && targets.is_empty() && !density.universal_apk {
                            self.error(d.0.at, "no enabled density splits", "include a density or set universalApk true");
                        }
                        for (name, item) in self.map(d, "versionCodeOffsets") {
                            if !targets.contains(&name) { self.error(item.at, format!("no enabled density split for '{name}'"), "name an included density"); }
                            if let Val::One(Value { kind: Kind::Int(offset), .. }) = &item.val {
                                match i32::try_from(*offset) {
                                    Ok(n) if n > 0 => { density.version_code_offsets.insert(name, n); }
                                    _ => self.error(item.at, "invalid versionCode offset", "use a positive 32-bit integer"),
                                }
                            }
                        }
                        for (name, item) in self.map(d, "versionNames") {
                            if !targets.contains(&name) { self.error(item.at, format!("no enabled density split for '{name}'"), "name an included density"); }
                            if let Some(value) = text_of(item) { density.version_names.insert(name, value); }
                        }
                    }
                }
                a.application_id = self.text(r, "applicationId");
                a.version_code = self.given(r, "versionCode", |k| if let Kind::Int(i) = k { Some(*i) } else { None });
                a.keep_rules = self.items(r, "keepRules").iter().filter_map(keep_rules).collect();
                a.version_name = self.given_text(r, "versionName");
                a.dynamic_features = self.modules_in(r, "dynamicFeatures");
                a.asset_packs = self.modules_in(r, "assetPacks");
            }
            ModuleKind::AndroidLibrary if &*self.e.s.scopes[r.0.scope].block == "dynamicFeature" => {
                a.is_feature = true;
                a.keep_rules = self.items(r, "keepRules").iter().filter_map(keep_rules).collect();
            }
            ModuleKind::AndroidLibrary => {
                a.resource_prefix = match self.one(r, "resourcePrefix") {
                    Some(Kind::Sym(_)) => Some(prefix_from(if path == ":" { project_name } else { path })),
                    Some(Kind::Str(s)) => Some(s.to_string()),
                    _ => None,
                };
                a.consumer_keep_rules = self.texts(r, "consumerKeepRules");
                a.prefab_publishing = self.prefab_publishing(r);
            }
            _ => {
                a.application_id = self.text(r, "applicationId");
                a.tested_app = self.module_in(r, "app");
                a.self_instrumenting = self.flag(r, "selfInstrumenting");
            }
        }
        a
    }

    fn desugaring(&mut self, r: See<'e, 'a>) -> Option<Library> {
        let i = self.get(r, "desugaring")?;
        match &i.val {
            Val::One(_) => self.library(r, "desugaring"),
            Val::Rec(x) if &*self.e.s.scopes[x.scope].name == "Library" && x.get(self.e.s, "exclude").is_none() => self.library(See(x), "library"),
            _ => {
                self.error(i.at, "'desugaring' takes one library", "write :libs.name or \"group:name:version\"");
                None
            }
        }
    }

    fn build_types(&mut self, r: See<'e, 'a>, deps: &mut Vec<Dependency>) -> Vec<BuildType> {
        let written: Vec<(String, &'e Item<'a>)> = self.map(r, "buildTypes").collect();
        let mut names: Vec<&str> = vec!["debug", "release"];
        names.extend(written.iter().map(|w| w.0.as_str()).filter(|n| !matches!(*n, "debug" | "release")));
        let mut done: Vec<BuildType> = vec![];
        // One that starts from another comes after it, wherever it stands.
        let mut open: Vec<&str> = names.clone();
        while !open.is_empty() {
            let before = open.len();
            open.retain(|name| {
                let item = written.iter().find(|w| w.0 == *name).map(|w| w.1);
                let rec = item.and_then(|i| if let Val::Rec(x) = &i.val { Some(See(x)) } else { None });
                let like = rec.and_then(|x| self.text(x, "like"));
                let mut b = match &like {
                    None => BuildType { debuggable: *name == "debug", signing: (*name == "debug").then(|| "debug".into()), ..BuildType::default() },
                    Some(l) => match done.iter().find(|d| d.name == *l) {
                        Some(d) => d.clone(),
                        None if names.contains(&l.as_str()) => return true,
                        None => {
                            self.error(item.map_or(r.0.at, |i| i.at), format!("build type '{name}' is like ':{l}', which does not exist{}", mean(l, &names)), "");
                            BuildType::default()
                        }
                    },
                };
                b.name = name.to_string();
                if let Some(x) = rec {
                    if self.get(x, "pseudoLocalesEnabled").is_some() { b.pseudo_locales_enabled = self.flag(x, "pseudoLocalesEnabled"); }
                    if self.get(x, "debuggable").is_some() {
                        b.debuggable = self.flag(x, "debuggable");
                    }
                    if self.get(x, "profileable").is_some() {
                        b.profileable = Some(self.flag(x, "profileable"));
                    }
                    if self.get(x, "abiFilters").is_some() { b.abi_filters = self.texts(x, "abiFilters"); }
                    if let Some(level) = self.text(x, "debugSymbolLevel") {
                        if !matches!(level.as_str(), "NONE" | "SYMBOL_TABLE" | "FULL") {
                            self.error(x.0.at, "unknown native debugSymbolLevel", "use NONE, SYMBOL_TABLE or FULL");
                        }
                        b.debug_symbol_level = Some(level);
                    }
                    b.minify = self.switch(x, "minify").or(b.minify);
                    b.shrink_resources = self.switch(x, "shrinkResources").or(b.shrink_resources);
                    if self.get(x, "consumerKeepRules").is_some() { b.consumer_keep_rules = self.texts(x, "consumerKeepRules"); }
                    if self.get(x, "keepRules").is_some() {
                        b.keep_rules = self.items(x, "keepRules").iter().filter_map(keep_rules).collect();
                    }
                    b.application_id_suffix = self.text(x, "applicationIdSuffix").or(b.application_id_suffix);
                    b.version_name_suffix = self.text(x, "versionNameSuffix").or(b.version_name_suffix);
                    if let Some(key) = self.text(x, "signing") {
                        b.signing = Some(key);
                        b.unsigned = false;
                    }
                    if let Some(field) = self.get(x, "unsigned") {
                        b.unsigned = self.flag(x, "unsigned");
                        if b.unsigned {
                            if self.get(x, "signing").is_some() {
                                self.error(field.at, "choose either unsigned true or a signing key", "");
                            }
                            b.signing = None;
                        }
                    }
                    if self.get(x, "fallbacks").is_some() {
                        b.fallbacks = self.texts(x, "fallbacks");
                    }
                    for p in self.text_map(x, "resValues") {
                        b.res_values.retain(|o| o.0 != p.0);
                        b.res_values.push(p);
                    }
                    for g in self.generated_assets(x) {
                        b.generated_assets.retain(|o| o.0 != g.0);
                        b.generated_assets.push(g);
                    }
                    for p in self.placeholders(x) {
                        b.placeholders.retain(|o| o.0 != p.0);
                        b.placeholders.push(p);
                    }
                    for c in self.constants(x) {
                        b.build_config.retain(|o| o.name != c.name);
                        b.build_config.push(c);
                    }
                    self.all_dependencies(x, Some(name), None, deps);
                }
                done.push(b);
                false
            });
            if open.len() == before {
                self.error(r.0.at, format!("the build types {} are like each other", open.join(", ")), "one of them must start from debug or release");
                break;
            }
        }
        done.sort_by_key(|b| names.iter().position(|n| *n == b.name));
        done
    }

    fn compiler_plugins(&mut self, r: See<'e, 'a>) -> Vec<CompilerPlugin> {
        let mut all = Vec::<CompilerPlugin>::new();
        for i in self.items(r, "compilerPlugins") {
            let Val::Rec(x) = &i.val else { continue };
            let x = See(x);
            let id = self.text(x, "id").unwrap_or_default();
            if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) {
                self.error(i.at, "invalid compiler plugin id", "use the plugin id that follows -P plugin:, such as org.jetbrains.kotlin.allopen");
            }
            if matches!(id.as_str(), Metro::PLUGIN | "androidx.compose.compiler.plugins.kotlin" |
                "org.jetbrains.kotlinx.serialization" | "org.jetbrains.kotlin.parcelize" | "org.jetbrains.kotlin.kapt3") {
                self.error(i.at, format!("{id} is a built-in compiler plugin"), "use its dedicated Tandoor feature");
            }
            if all.iter().any(|p| p.id == id) {
                self.error(i.at, format!("compiler plugin {id} occurs twice"), "list all its options together");
            }
            let dep = self.library(x, "dep");
            let jar = self.text(x, "jar");
            if self.get(x, "dep").is_some() == jar.is_some() {
                self.error(i.at, "a compiler plugin needs exactly one of dep or jar", "use Maven coordinates or a local JAR");
            }
            if dep.as_ref().is_some_and(|d| d.version.is_none()) {
                self.error(i.at, "a compiler plugin needs a version", "use group:name:version or a versioned catalog entry");
            }
            if jar.as_ref().is_some_and(|j| !j.ends_with(".jar") || Path::new(j).is_absolute()) {
                self.error(i.at, "a compiler plugin jar must be a relative .jar path", "give its location relative to this module");
            }
            let options = self.texts(x, "options");
            for option in &options {
                if !option.split_once('=').is_some_and(|(key, _)| !key.is_empty() && !key.contains(':') && !key.contains(char::is_whitespace)) {
                    self.error(i.at, "a compiler plugin option needs name=value", "for example annotation=example.Open");
                }
            }
            let outputs = self.get(x, "outputs").is_some().then(|| self.texts(x, "outputs"));
            for (n, name) in outputs.iter().flatten().enumerate() {
                if name.starts_with('.') || name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) {
                    self.error(i.at, "invalid name of a compiler plugin output", "give the name of the option that takes the folder, such as reportDir");
                } else if outputs.iter().flatten().take(n).any(|o| o == name) || options.iter().any(|o| o.split_once('=').is_some_and(|(key, _)| key == name)) {
                    self.error(i.at, format!("compiler plugin option {name} is given twice"), "Tandoor sets the options in `outputs` itself");
                }
            }
            all.push(CompilerPlugin { id, dep, jar, options, outputs, tests_only: self.flag(x, "testsOnly") });
        }
        all
    }

    fn features(&mut self, rec: &'e Rec<'a>, types: Option<&[String]>, plugin: AndroidPlugin) -> Features {
        let s = self.e.s;
        let on = |name: &str| rec.ext(s, name).map(See);
        let no = Given::Here(false);
        for (feature, list) in [("coverage", "measuredIn"), ("googleServices", "optionalIn")] {
            let (Some(x), Some(types)) = (on(feature), types) else { continue };
            for i in self.items(x, list) {
                if let Some(name) = text_of(i).filter(|n| !types.contains(n)) {
                    self.error(i.at, format!("there is no build type ':{name}'{}", mean(&name, types)), "");
                }
            }
        }
        if let Some(x) = on("baselineProfile") {
            let devices: Vec<String> = self.rec(See(rec), "testing").and_then(|t| self.rec(t, "device")).map_or(vec![], |d| self.map(d, "managedDevices").map(|m| m.0).collect());
            for i in self.items(x, "managedDevices") {
                if let Some(name) = text_of(i).filter(|n| !devices.contains(n)) {
                    self.error(i.at, format!("this module has no managed device \"{name}\"{}", mean(&name, &devices)), "describe it in `testing { device { managedDevices [...] } }`");
                }
            }
        }
        if let Some(x) = on("nativeCode").filter(|x| self.get(*x, "ndkBuild").is_some()) {
            if let Some(i) = self.get(x, "cmake").filter(|i| i.at.by == By::File) {
                self.error(i.at, "a module builds its native code with CMake or with ndk-build, not with both", "remove `cmake` or `ndkBuild`");
            }
        }
        Features {
            compose_resources: on("composeResources").map(|x| {
                let package = self.text(x, "packageOfResClass").unwrap_or_default();
                let class_name = self.text(x, "nameOfResClass").unwrap_or_else(|| "Res".into());
                let ident = |name: &str| !name.is_empty() && name.bytes().enumerate().all(|(i, c)|
                    c == b'_' || c.is_ascii_alphabetic() || i > 0 && c.is_ascii_digit());
                if !ident(&class_name) || !package.split('.').all(ident) {
                    self.error(x.0.at, "invalid Compose resource class or package", "use a class name and a dot-separated package");
                }
                let source_directory = self.text(x, "sourceDirectory");
                if source_directory.as_deref().is_some_and(|dir| !ComposeResources::valid_source_directory(dir)) {
                    self.error(x.0.at, "invalid Compose resource sourceDirectory", "use a module-relative source directory without traversal or generated output paths");
                }
                ComposeResources { package, class_name, public: self.flag(x, "publicResClass"), source_directory }
            }),
            compose: on("compose").map(|x| Compose {
                stability_files: self.texts(x, "stabilityFiles"),
                metrics: self.switch(x, "metrics").unwrap_or(no.clone()),
                reports: self.switch(x, "reports").unwrap_or(no.clone()),
            }),
            // A module without Android puts nothing together, so there is nothing to aggregate.
            hilt: on("hilt").map(|x| Hilt { aggregate: &*s.scopes[x.0.scope].name == "HiltAndroid" && self.flag(x, "aggregate") }),
            room: on("room").map(|x| {
                let version = self.int(x, "version").unwrap_or(2);
                if !matches!(version, 2 | 3) {
                    self.error(self.get(x, "version").map_or(x.0.at, |i| i.at), format!("unsupported Room version {version}"), "use 2 or 3");
                }
                Room { schema_directory: self.text(x, "schemaDirectory"), generate_kotlin: self.flag(x, "generateKotlin"), version }
            }),
            kotlin_serialization: on("kotlinSerialization").is_some() || on("serialization").is_some(),
            parcelize: on("parcelize").is_some(),
            view_binding: on("viewBinding").map(|x| self.version(x, "version").unwrap_or_else(|| plugin.version().into())),
            data_binding: on("dataBinding").map(|x| DataBinding {
                version: self.version(x, "version").unwrap_or_else(|| plugin.version().into()),
                default_adapters: self.flag(x, "addDefaultAdapters"),
                ktx: self.flag(x, "addKtx"),
            }),
            aidl: on("aidl").is_some(),
            native_code: on("nativeCode").map(|x| NativeCode {
                cmake: self.text(x, "cmake").unwrap_or_default(),
                ndk_build: self.text(x, "ndkBuild"),
                ndk: self.text(x, "ndk").unwrap_or_default(),
                cmake_version: self.text(x, "cmakeVersion").unwrap_or_default(),
                abis: self.texts(x, "abis"),
                arguments: self.texts(x, "arguments"),
                c_flags: self.texts(x, "cFlags"),
                cpp_flags: self.texts(x, "cppFlags"),
                targets: self.texts(x, "targets"),
            }),
            prefab: on("prefab").is_some(),
            compiler_plugins: self.compiler_plugins(See(rec)),
            strict_deps: self.flag(See(rec), "strictDeps"),
            ksp_declaration_providers: self.texts(See(rec), "kspDeclarationProviders").into_iter().collect(),
            metro: on("metro").map(|x| Metro { version: self.version(x, "version").unwrap_or_default(), options: self.map(x, "options").filter_map(|(k, i)| Some((k, text_of(i)?))).collect() }),
            sql_delight: on("sqlDelight").map(|x| {
                let database = self.text(x, "database").unwrap_or_default();
                let package_name = self.text(x, "packageName").unwrap_or_default();
                let ident = |name: &str| !name.is_empty() && name.bytes().enumerate().all(|(i, c)|
                    c == b'_' || c.is_ascii_alphabetic() || i > 0 && c.is_ascii_digit());
                if !ident(&database) || !package_name.split('.').all(ident) {
                    self.error(x.0.at, "invalid SQLDelight database or packageName", "use a class name and a dot-separated package");
                }
                SqlDelight { database, package_name, verify_migrations: self.flag(x, "verifyMigrations") }
            }),
            protobuf: on("protobuf").and_then(|x| Some(Protobuf { protoc: self.library(x, "protoc")?, lite: self.flag(x, "lite"), kotlin: self.flag(x, "kotlin") })),
            google_services: on("googleServices").map(|x| GoogleServices { optional_in: self.texts(x, "optionalIn") }),
            firebase_performance: on("firebasePerformance").is_some(),
            crashlytics: on("crashlytics").map(|x| Crashlytics { upload_mappings: self.switch(x, "uploadMappings").unwrap_or(Given::Here(true)) }),
            oss_licenses: on("ossLicenses").is_some(),
            baseline_profile: on("baselineProfile").map(|x| BaselineProfile {
                from: self.module_in(x, "from"),
                automatic_generation: self.flag(x, "automaticGeneration"),
                dex_layout_optimization: self.flag(x, "dexLayoutOptimization"),
                managed_devices: self.texts(x, "managedDevices"),
                use_connected_devices: self.flag(x, "useConnectedDevices"),
            }),
            coverage: on("coverage").map(|x| Coverage { measured_in: self.texts(x, "measuredIn"), jacoco: self.version(x, "jacoco"), exclude: self.texts(x, "exclude") }),
            roborazzi: on("roborazzi").is_some(),
            paparazzi: on("paparazzi").is_some(),
            ktlint: on("ktlint").map(|x| Ktlint {
                version: self.tool_version(x, "ktlint"),
                rule_sets: self.tool_libraries(x, "ruleSets"),
                editor_config: self.text(x, "editorConfig"),
                baseline: self.text(x, "baseline"),
                scripts: self.flag(x, "scripts"),
                files: self.chosen(x),
            }),
            detekt: on("detekt").map(|x| Detekt {
                version: self.tool_version(x, "detekt"),
                plugins: self.tool_libraries(x, "plugins"),
                type_resolution: self.flag(x, "typeResolution"),
                auto_correct: self.flag(x, "autoCorrect"),
                classpath: {
                    let before = self.errors.len();
                    let libraries = self.tool_libraries(x, "classpath");
                    if let Some(i) = self.get(x, "classpath").filter(|_| libraries.is_empty() && self.errors.len() == before) {
                        self.error(i.at, "detekt classpath needs at least one library", "omit classpath to run without type resolution");
                    }
                    libraries
                },
                config: self.texts(x, "config"),
                baseline: self.text(x, "baseline"),
                build_upon_default: self.flag(x, "buildUponDefaultConfig"),
                all_rules: self.flag(x, "allRules"),
                disable_defaults: self.flag(x, "disableDefaultRuleSets"),
                files: self.chosen(x),
            }),
            asset_pack: None,
            desktop_application: on("desktopApplication").map(|x| {
                let main_class = self.text(x, "mainClass").unwrap_or_default();
                if main_class.is_empty() || main_class.chars().any(char::is_whitespace) {
                    self.error(self.get(x, "mainClass").map_or(x.0.at, |i| i.at), "desktopApplication needs a valid mainClass", "for example \"com.example.MainKt\"");
                }
                let native_helpers = self.items(x, "nativeHelpers").iter().filter_map(|item| {
                    let Val::Rec(h) = &item.val else { return None };
                    let h = See(h);
                    let kind = self.text(h, "kind").unwrap_or_else(|| "executable".into());
                    if !matches!(kind.as_str(), "executable" | "dylib") {
                        self.error(self.get(h, "kind").map_or(item.at, |i| i.at), format!("unsupported nativeHelper kind \"{kind}\""), "use \"executable\" or \"dylib\"");
                    }
                    let target_os = self.text(h, "targetOs").unwrap_or_else(|| "macos".into());
                    if !matches!(target_os.as_str(), "macos" | "linux" | "windows") {
                        self.error(self.get(h, "targetOs").map_or(item.at, |i| i.at), format!("unsupported nativeHelper targetOs \"{target_os}\""), "use \"macos\", \"linux\" or \"windows\"");
                    }
                    Some(NativeHelper {
                        source: self.text(h, "source").unwrap_or_default(),
                        output: self.text(h, "output").unwrap_or_default(),
                        kind,
                        module_name: self.text(h, "moduleName"),
                        target_os,
                        min_os_version: self.text(h, "minOsVersion"),
                        optimize: self.flag(h, "optimize"),
                        args: self.texts(h, "args"),
                    })
                }).collect();
                let platform = |name: &str| self.rec(x, name).map(|p| DesktopPlatform { icon_file: self.text(p, "iconFile") });
                DesktopApplication {
                    main_class,
                    jvm_args: self.texts(x, "jvmArgs"),
                    package_name: self.text(x, "packageName"),
                    package_version: self.text(x, "packageVersion"),
                    description: self.text(x, "description"),
                    vendor: self.text(x, "vendor"),
                    modules: self.texts(x, "modules"),
                    app_resources_root_dir: self.text(x, "appResourcesRootDir"),
                    mac_os: self.rec(x, "macOS").map(|m| DesktopMacOs {
                        bundle_id: self.text(m, "bundleID"),
                        dock_name: self.text(m, "dockName"),
                        app_category: self.text(m, "appCategory"),
                        minimum_system_version: self.text(m, "minimumSystemVersion"),
                        icon_file: self.text(m, "iconFile"),
                        info_plist_extra_xml: self.text(m, "infoPlistExtraXml"),
                    }),
                    linux: platform("linux"),
                    windows: platform("windows"),
                    native_helpers,
                }
            }),
        }
    }
}

fn text_of(i: &Item) -> Option<String> {
    match &i.val {
        Val::One(Value { kind: Kind::Str(s) | Kind::Sym(s) | Kind::Ident(s), .. }) => Some(s.to_string()),
        _ => None,
    }
}

fn parts_of(notation: &str) -> usize {
    notation.split(':').count()
}

fn keep_rules(i: &Item) -> Option<KeepRules> {
    match &i.val {
        Val::One(Value { kind: Kind::Sym(s), .. }) if &**s == "android" => Some(KeepRules::Sdk("proguard-android.txt")),
        Val::One(Value { kind: Kind::Sym(_), .. }) => Some(KeepRules::Sdk("proguard-android-optimize.txt")),
        _ => text_of(i).map(KeepRules::File),
    }
}

/// `:core:data-test` gives `core_data_test_`: the words of the path, each once.
pub(crate) fn prefix_from(path: &str) -> String {
    let mut words: Vec<&str> = vec![];
    for w in path.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()) {
        if !words.contains(&w) {
            words.push(w);
        }
    }
    words.join("_").to_lowercase() + "_"
}

/// Validates a BCP-47 locale tag (`language[-Script][-REGION]`) for `packaging.defaultLocale`.
fn valid_bcp47_locale(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() || trimmed.contains(['_', '+']) {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    let Some(lang) = parts.first() else { return false };
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let mut idx = 1;
    if let Some(p) = parts.get(idx) {
        if p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()) {
            idx += 1;
        }
    }
    if let Some(p) = parts.get(idx) {
        let is_alpha2 = p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic());
        let is_digit3 = p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit());
        if is_alpha2 || is_digit3 {
            idx += 1;
        }
    }
    idx == parts.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(app_extra: &str, lib_extra: &str) -> Result<Project, String> {
        let root = "project {\n  name \"x\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n".to_string();
        let app = format!("androidApplication {{\n  applicationId \"a.b\"\n  namespace \"a.b\"\n  {app_extra}\n}}\n");
        let lib = format!("androidLibrary {{\n  namespace \"a.lib\"\n  {lib_extra}\n}}\n");
        let s = Sources::parse(Path::new("."), root, None, vec![("app".into(), app), ("lib".into(), lib)])
            .map_err(|e| e.into_iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n"))?;
        Evaluated::new(&s).project().map_err(|e| e.into_iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n"))
    }

    #[test]
    fn kmp_projects_select_one_source_hierarchy_per_consumer() {
        let sources = Sources::parse(Path::new("."), r#"project { name "demo", tools { kotlin "2.4.21" } }"#.into(), None, vec![
            ("shared".into(), r#"kmpLibrary {
              targets {
                android { namespace "demo.shared", compileSdk 36, minSdk 24 }
                jvm { java 11 }
                iosArm64 { framework { baseName "Demo", isStatic true } }
                linuxX64 {}
              }
              sourceSets {
                commonMain { dependencies { api ["g:common:1"] } }
                appleMain { implementation ["g:apple:1"] }
                androidUnitTest { compileOnly ["g:test:1"] }
              }
              serialization {}
              compose {}
            }"#.into()),
            ("desktop".into(), "jvmLibrary { dependencies { api [:projects.shared] } }".into()),
            ("app".into(), r#"androidLibrary { namespace "demo.app", compileSdk 36, minSdk 24, dependencies { api [:projects.shared] } }"#.into())
        ]).unwrap();
        let p = Evaluated::new(&sources).project().unwrap();
        assert!(matches!(&p.module(":desktop").unwrap().dependencies[0].on, On::Module(n) if n == ":shared@jvm"));
        assert!(matches!(&p.module(":app").unwrap().dependencies[0].on, On::Module(n) if n == ":shared"));
        assert_eq!(p.module(":shared@jvm").unwrap().java, 11);
        for path in [":shared", ":shared@jvm"] {
            let stdlib = p.module(path).unwrap().dependencies.iter().find(|d| d.via == Some("kotlin")).unwrap();
            assert_eq!(stdlib.configuration(), "commonMainApi");
        }
        let ios = p.module(":shared@iosArm64").unwrap();
        assert_eq!(ios.konan(), Some("ios_arm64"));
        assert_eq!(ios.kotlin.kmp.as_ref().unwrap().framework, Some(("Demo".into(),true)));
        assert!(ios.features.kotlin_serialization && ios.features.compose.is_some());
        let sees = |m: &Module, name: &str| m.dependencies.iter().any(|d| matches!(&d.on, On::Library(l) if l.name == name));
        assert!(sees(ios, "common") && sees(ios, "apple") && !sees(ios, "test"));
        assert!(!sees(p.module(":shared@linuxX64").unwrap(), "apple"));
        assert!(sees(p.module(":shared").unwrap(), "test"));
    }

    fn shared_project(extra: &str) -> Result<Project, String> {
        let sources = Sources::parse(Path::new("."), r#"project { name "demo", tools { kotlin "2.4.21" } }"#.into(), None, vec![
            ("shared".into(), format!("kmpLibrary {{ jvm {{}}, iosArm64 {{}}, {extra} }}"))
        ]).unwrap();
        Evaluated::new(&sources).project().map_err(|e| e.into_iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n"))
    }

    #[test]
    fn compose_resource_directory_is_module_relative_and_optional() {
        let prefix = r#"composeResources { packageOfResClass "demo.resources""#;
        let project = shared_project(&format!("{prefix} }}")).unwrap();
        assert!(project.module(":shared").unwrap().features.compose_resources.as_ref().unwrap().source_directory.is_none());
        for bad in ["", ".", "..", "src/../other", "src/./data", "src//data", "dir/", "src/ ", "/tmp/data",
                    "C:/data", "build/inputs", "src/generated/assets", "Build/assets", ".gradle/cache", ".tandoor/out", ".git/data"] {
            let result = shared_project(&format!(r#"{prefix}, sourceDirectory "{bad}" }}"#));
            assert!(result.unwrap_err().contains("invalid Compose resource sourceDirectory"), "{bad:?}");
        }
    }

    #[test]
    fn custom_kmp_hierarchies_preserve_diamonds_and_scope_dependencies() {
        let p = shared_project(r#"
            customSourceSets [
              nonAndroidMain: { dependsOn ["commonMain"], api ["g:other:1"] },
              nonWebMain: { dependsOn ["commonMain"], dependencies { implementation ["g:shared:1"] } },
              nonWebTest: { dependsOn ["commonTest"], implementation ["g:testing:1"] },
            ]
            sourceSets {
              jvmMain { dependsOn ["nonAndroidMain", "nonWebMain"] }
              jvmTest { dependsOn ["nonWebTest"] }
              iosMain { dependsOn ["appleMain", "nonWebMain"] }
            }
        "#).unwrap();
        let jvm = p.module(":shared").unwrap();
        let ios = p.module(":shared@iosArm64").unwrap();
        let k = jvm.kotlin.kmp.as_ref().unwrap();
        assert_eq!(k.sets(false), ["commonMain", "nonAndroidMain", "nonWebMain", "jvmMain"]);
        assert_eq!(k.refines(false), ["jvmMain:nonAndroidMain", "jvmMain:nonWebMain", "nonAndroidMain:commonMain", "nonWebMain:commonMain"]);
        assert_eq!(k.sets(true), ["commonTest", "nonWebTest", "jvmTest"]);
        assert_eq!(ios.kotlin.kmp.as_ref().unwrap().sets(false), ["commonMain", "nativeMain", "appleMain", "nonWebMain", "iosMain", "iosArm64Main"]);
        let sees = |m: &Module, name: &str, scope| m.dependencies.iter().any(|d| d.scope == scope && matches!(&d.on, On::Library(l) if l.name == name));
        assert!(sees(jvm, "other", Scope::Main) && !sees(ios, "other", Scope::Main));
        assert!(sees(jvm, "shared", Scope::Main) && sees(ios, "shared", Scope::Main));
        assert!(sees(jvm, "testing", Scope::Unit) && !sees(jvm, "testing", Scope::Main));
        assert!(!sees(ios, "testing", Scope::Unit));
    }

    #[test]
    fn bad_kmp_source_set_edges_are_rejected() {
        for (settings, reason) in [
            (r#"jvmMain { dependsOn ["missingMain"] }"#, "unknown KMP source set"),
            (r#"jvmMain { dependsOn ["iosMain"] }"#, "unavailable for jvm"),
            (r#"jvmMain { dependsOn ["commonTest"] }"#, "wrong source scope"),
            (r#"jvmMain { dependsOn ["commonMain", "commonMain"] }"#, "duplicate KMP dependsOn"),
            (r#"customSourceSets [extraMain: { dependsOn ["commonMain"] }]"#, "unused KMP"),
            (r#"customSourceSets ["../badMain": { dependsOn ["commonMain"] }]"#, "invalid custom KMP"),
            (r#"customSourceSets [jvmMain: { dependsOn ["commonMain"] }]"#, "invalid custom KMP"),
            (r#"customSourceSets [extraMain: { dependsOn ["jvmMain"] }], jvmMain { dependsOn ["extraMain"] }"#, "cycle in KMP"),
            (r#"customSourceSets [extraMain: {}], jvmMain { dependsOn ["extraMain"] }"#, "only commonMain"),
        ] {
            let message = shared_project(settings).unwrap_err();
            assert!(message.contains(reason), "{settings}: {message}");
        }
    }

    #[test]
    fn kmp_custom_jvm_name_host_test_room3_exports_and_desktop_app_parse() {
        let s = Sources::parse(Path::new("."), r#"project {
            name "demo"
            tools { kotlin "2.4.21", ksp "2.3.14", androidPlugin "9.6.0-alpha08" }
        }"#.into(), None, vec![
            ("core".into(), r#"kmpLibrary {
                android { namespace "a.core", compileSdk 37, minSdk 33, hostTest true, deviceTest true }
                jvm { name "desktop", java 11 }
                iosArm64 {}
                iosSimulatorArm64 {}
                room { schemaDirectory "schemas", version 3 }
                customSourceSets [
                    desktopMain: { implementation ["a:desk:1"], ksp ["androidx.room3:room3-compiler:3.0.3"] },
                    desktopTest: { implementation ["a:dtest:1"] }
                ]
                commonTest { implementation ["a:common-test:1"] }
                androidMain { runtimeClasspath ["a:tooling:1"] }
                androidHostTest { implementation ["a:htest:1"] }
                androidDeviceTest { implementation ["a:devtest:1"] }
                sources [desktopMain: { kotlin ["src/skiaMain/kotlin"] }]
            }"#.into()),
            ("app".into(), r#"kmpLibrary {
                android { namespace "a.app", compileSdk 37, minSdk 33, hostTest true }
                jvm { name "desktop" }
                iosArm64 { framework { baseName "Shared", isStatic true, export [:projects.core] } }
                iosSimulatorArm64 {
                    framework { baseName "Shared", isStatic true, export [:projects.core] }
                    testModules [:projects.core]
                    testSuites [
                        ui: { includeTests ["a.ui.*"], excludeTests ["a.ui.Slow*"] }
                    ]
                }
                commonMain { api [:projects.core] }
            }"#.into()),
            ("desktopApp".into(), r#"jvmLibrary {
                java 21
                dependencies { implementation [:projects.app] }
                desktopApplication {
                    mainClass "a.desktop.MainKt"
                    jvmArgs ["-Xmx2g"]
                    packageName "Demo"
                    packageVersion "1.0.0"
                    modules ["java.desktop"]
                    macOS { bundleID "a.demo", dockName "Demo", minimumSystemVersion "12.0", iconFile "icons/Demo.icns" }
                    nativeHelpers [{ source "macos/Helper.swift", output "macos-arm64/Helper", kind "executable", targetOs "macos", minOsVersion "12" }]
                }
            }"#.into()),
        ]).unwrap();
        let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(p.android_plugin, AndroidPlugin::V9_6_0Alpha08);
        let core_android = p.module(":core").unwrap();
        assert_eq!(core_android.features.room.as_ref().unwrap().version, 3);
        assert_eq!(core_android.kotlin.kmp.as_ref().unwrap().sets(true), ["commonTest", "androidHostTest"]);
        let device: Vec<_> = core_android.dependencies.iter().filter(|d| d.scope == Scope::Device).map(Dependency::configuration).collect();
        assert_eq!(device, ["commonTestImplementation", "androidDeviceTestImplementation"]);
        let mut synthetic = core_android.kotlin.kmp.clone().unwrap();
        synthetic.use_device_test_hierarchy();
        assert_eq!(synthetic.sets(true), ["commonTest", "androidDeviceTest"]);
        assert_eq!(synthetic.refines(true), ["androidDeviceTest:commonTest"]);
        assert!(core_android.dependencies.iter().any(|d| d.bucket == Bucket::RuntimeClasspath && d.configuration() == "androidRuntimeClasspath"));
        assert!(!core_android.unit_tests().dependencies.iter().any(|d| d.bucket == Bucket::RuntimeClasspath));
        let core_jvm = p.module(":core@jvm").unwrap();
        let k_jvm = core_jvm.kotlin.kmp.as_ref().unwrap();
        assert_eq!(k_jvm.target_name, "desktop");
        assert!(!core_jvm.dependencies.iter().any(|d| d.bucket == Bucket::RuntimeClasspath || d.scope == Scope::Device));
        assert_eq!(k_jvm.sets(false), ["commonMain", "desktopMain"]);
        assert_eq!(k_jvm.sets(true), ["commonTest", "desktopTest"]);
        assert!(core_jvm.dependencies.iter().any(|d| d.configuration() == "kspDesktop"));
        assert!(core_jvm.dependencies.iter().any(|d| d.configuration() == "desktopMainImplementation"));
        let app_sim = p.module(":app@iosSimulatorArm64").unwrap();
        let k_sim = app_sim.kotlin.kmp.as_ref().unwrap();
        assert_eq!(k_sim.framework_exports, [On::Module(":core@iosSimulatorArm64".into())]);
        assert_eq!(k_sim.test_modules, [":core@iosSimulatorArm64"]);
        assert_eq!(k_sim.test_suites["ui"].include_tests, ["a.ui.*"]);
        assert_eq!(k_sim.test_suites["ui"].exclude_tests, ["a.ui.Slow*"]);
        let desktop = p.module(":desktopApp").unwrap();
        assert!(desktop.dependencies.iter().any(|d| d.on == On::Module(":app@jvm".into())));
        let da = desktop.features.desktop_application.as_ref().unwrap();
        assert_eq!(da.main_class, "a.desktop.MainKt");
        assert_eq!(da.mac_os.as_ref().unwrap().bundle_id.as_deref(), Some("a.demo"));
        assert_eq!(da.native_helpers.len(), 1);
    }

    #[test]
    fn abi_splits_and_locale_config_parse_and_validate() {
        let p = eval(
            r#"splits { abi { enable true, include ["x86_64", "arm64-v8a", "x86"], exclude ["x86"], universalApk true } }
               packaging { generateLocaleConfig true, defaultLocale "en-US" }"#,
            "",
        ).unwrap();
        let a = p.module(":app").unwrap().android.as_ref().unwrap();
        assert!(a.splits.abi.enable);
        assert!(a.splits.abi.universal_apk);
        assert_eq!(a.splits.abi.abis(), ["arm64-v8a", "x86_64"]);
        assert!(a.packaging.generate_locale_config);
        assert_eq!(a.packaging.default_locale.as_deref(), Some("en-US"));

        // Omitting include uses AGP's default 4 ABIs minus exclude.
        let p = eval(r#"splits { abi { enable true, exclude ["x86"] } }"#, "").unwrap();
        assert_eq!(p.module(":app").unwrap().android.as_ref().unwrap().splits.abi.abis(), ["arm64-v8a", "armeabi-v7a", "x86_64"]);

        for extra in [
            r#"enable false, versionCodeOffsets ["arm64-v8a": 1]"#,
            r#"enable true, exclude ["x86"], versionCodeOffsets ["x86": 1]"#,
            r#"enable true, versionCodeOffsets ["universal": 1]"#,
            r#"enable true, versionCodeOffsets ["x86": 2147483648]"#,
            r#"enable true, versionCodeOffsets ["x86": 0]"#,
        ] {
            assert!(eval(&format!("splits {{ abi {{ {extra} }} }}"), "").is_err(), "{extra}");
        }
        assert!(eval(r#"splits { abi { enable true, universalApk true } }
            packaging { nativeLibraries { abiFilters ["arm64-v8a"] } }"#, "").unwrap_err().contains("cannot be combined"));

        // Disabled splits produce empty ABI list.
        let p = eval(r#"splits { abi { enable false, include ["arm64-v8a"] } }"#, "").unwrap();
        assert!(p.module(":app").unwrap().android.as_ref().unwrap().splits.abi.abis().is_empty());

        // Validation errors.
        assert!(eval(r#"splits { abi { enable true, include ["bogus-abi"] } }"#, "").unwrap_err().contains("unknown ABI"));
        assert!(eval(r#"splits { abi { enable true, exclude ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"] } }"#, "").unwrap_err().contains("no ABIs"));
        assert!(eval(r#"splits { abi { enable true, include ["arm64-v8a"] } } packaging { nativeLibraries { abiFilters ["arm64-v8a"] } }"#, "").unwrap_err().contains("cannot be combined"));
        assert!(eval(r#"splits { abi { enable true, include ["arm64-v8a", "x86"], universalApk true } } packaging { nativeLibraries { abiFilters ["arm64-v8a"] } }"#, "").unwrap_err().contains("cannot be combined"));
        assert!(eval(r#"packaging { defaultLocale "en-US" }"#, "").unwrap_err().contains("requires generateLocaleConfig"));
        assert!(eval(r#"packaging { generateLocaleConfig true, defaultLocale "en_US" }"#, "").unwrap_err().contains("invalid defaultLocale"));
        assert!(eval("", r#"packaging { generateLocaleConfig true }"#).unwrap_err().contains("only supported on androidApplication"));
    }
}
