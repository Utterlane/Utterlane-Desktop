//! Choosing the bundled CrispASR engine variant that matches the host CPU, and
//! recognising the engine's own instruction-set refusal.
//!
//! # Why several engines are shipped
//!
//! A ggml CPU build bakes in the instruction set of the machine that compiled
//! it: `GGML_NATIVE` defaults to `ON`, and with MSVC ggml runs
//! `FindSIMD.cmake`, which probes the *build host* and selects `/arch:AVX2` or
//! `/arch:AVX512`. The 0.31.0-0.31.2 Windows packages were built on a runner with
//! AVX-512, so their `ggml-cpu.dll` required AVX-512 and every other machine was
//! refused at the first compute step.
//!
//! The release therefore builds the same pinned source once per tier and ships
//! the complete engine for each. This module decides which one to launch, once
//! per process, from the application's own directory. The decision is stable for
//! the life of the process, so the resident decoder's lease, the speaker worker
//! and the CLI all resolve to the same directory.
//!
//! # What is detected
//!
//! Only the instruction sets that actually change the engine build's
//! requirements:
//!
//! | tier | emitted by the build | host must have |
//! | --- | --- | --- |
//! | `baseline` | generic x86-64 (MSVC x64 emits SSE2) | nothing beyond x86-64 |
//! | `avx2` | `/arch:AVX2` + BMI2 (ggml's "haswell") | AVX, AVX2, FMA, F16C, BMI2 |
//! | `avx512` | `/arch:AVX512` + the avx2 set (ggml's "skylakex") | the avx2 set and AVX512F |
//!
//! `std::is_x86_feature_detected!` combines the CPUID feature bit with the
//! operating system's XSAVE state, so AVX-512 is reported unavailable when the
//! kernel does not enable the ZMM register state, exactly as the engine's own
//! guard does. On other architectures nothing is detected and the baseline
//! directory is used, which is also what a distribution that ships a single
//! engine has always had.

use std::path::{Path, PathBuf};

/// One shipped engine variant, ordered from the generic floor to the most
/// capable build.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum CpuTier {
    /// Generic x86-64 engine in `crispasr/` itself.
    Baseline,
    /// AVX2/FMA/F16C/BMI2 engine in `crispasr/avx2/`.
    Avx2,
    /// AVX-512F engine in `crispasr/avx512/`.
    Avx512,
}

impl CpuTier {
    /// Selection order: the first tier this CPU supports is used.
    pub const PREFERENCE: [Self; 3] = [Self::Avx512, Self::Avx2, Self::Baseline];

    /// Package subdirectory below `crispasr/`, or `None` when the engine sits
    /// directly in `crispasr/`.
    pub fn directory(self) -> Option<&'static str> {
        match self {
            Self::Baseline => None,
            Self::Avx2 => Some("avx2"),
            Self::Avx512 => Some("avx512"),
        }
    }

    /// Short label for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "baseline x86-64",
            Self::Avx2 => "AVX2",
            Self::Avx512 => "AVX-512",
        }
    }

    /// Instruction sets the compiled engine emits, spelled as CrispASR's own
    /// instruction-set guard spells them. Used to explain a refusal.
    pub fn requires(self) -> &'static [&'static str] {
        match self {
            Self::Baseline => &[],
            Self::Avx2 => &["AVX", "AVX2", "FMA", "F16C", "BMI2"],
            Self::Avx512 => &["AVX", "AVX2", "FMA", "F16C", "BMI2", "AVX512F"],
        }
    }
}

/// The x86 instruction sets that distinguish the shipped engine tiers.
///
/// Every field is a plain boolean so the selection can be tested with any
/// synthetic CPU, including one this host cannot execute.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CpuFeatures {
    pub avx: bool,
    pub avx2: bool,
    pub fma: bool,
    pub f16c: bool,
    pub bmi2: bool,
    pub avx512f: bool,
}

impl CpuFeatures {
    /// Detect this host. Safe on every supported architecture.
    pub fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            // Runtime detection, not compile-time macros: the same binary runs on
            // every machine, which is the entire point of the tiered package.
            Self {
                avx: std::is_x86_feature_detected!("avx"),
                avx2: std::is_x86_feature_detected!("avx2"),
                fma: std::is_x86_feature_detected!("fma"),
                f16c: std::is_x86_feature_detected!("f16c"),
                bmi2: std::is_x86_feature_detected!("bmi2"),
                avx512f: std::is_x86_feature_detected!("avx512f"),
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            // Nothing to negotiate: other architectures ship one engine and the
            // OS handles instruction-set state.
            Self::default()
        }
    }

    /// The synthetic CPU of a machine with exactly the given instruction sets.
    /// Tests use it to exercise tiers this host cannot run.
    pub fn from_names(names: &[&str]) -> Self {
        let has = |name: &str| names.iter().any(|value| value.eq_ignore_ascii_case(name));
        Self {
            avx: has("AVX"),
            avx2: has("AVX2"),
            fma: has("FMA"),
            f16c: has("F16C"),
            bmi2: has("BMI2"),
            avx512f: has("AVX512F"),
        }
    }

    /// Can this CPU run that tier's build?
    pub fn supports(self, tier: CpuTier) -> bool {
        match tier {
            CpuTier::Baseline => true,
            CpuTier::Avx2 => self.avx && self.avx2 && self.fma && self.f16c && self.bmi2,
            CpuTier::Avx512 => self.supports(CpuTier::Avx2) && self.avx512f,
        }
    }

    /// Names of the instruction sets this CPU provides, for diagnostics.
    pub fn present(self) -> Vec<&'static str> {
        let mut names = Vec::new();
        for (name, available) in [
            ("AVX", self.avx),
            ("AVX2", self.avx2),
            ("FMA", self.fma),
            ("F16C", self.f16c),
            ("BMI2", self.bmi2),
            ("AVX512F", self.avx512f),
        ] {
            if available {
                names.push(name);
            }
        }
        names
    }

    /// Names of the instruction sets a tier needs and this CPU lacks.
    pub fn missing(self, tier: CpuTier) -> Vec<&'static str> {
        let present = self.present();
        tier.requires()
            .iter()
            .copied()
            .filter(|name| !present.contains(name))
            .collect()
    }
}

/// The bundled engine the application will launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BundledEngine {
    /// Which shipped variant was chosen.
    pub tier: CpuTier,
    /// Absolute, canonical executable inside the package.
    pub executable: PathBuf,
}

/// Pick the most capable bundled engine this CPU can run.
///
/// `host` is the application's own executable; the engines live beside it in
/// `crispasr/`. A tier whose directory is missing, redirected or incomplete is
/// skipped, so a partially copied package still starts a slower compatible
/// engine instead of failing outright. The returned path is canonical and is
/// never a redirect, which is the same rule the rest of this crate applies to a
/// selected engine.
///
/// This function runs no process and caches nothing; callers that need a stable
/// choice for the life of the process take the host from
/// [`std::env::current_exe`].
pub fn engine_in_root(engine_root: &Path, features: CpuFeatures) -> Option<BundledEngine> {
    let root_metadata = std::fs::symlink_metadata(engine_root).ok()?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return None;
    }
    let canonical_root = engine_root.canonicalize().ok()?;
    for tier in CpuTier::PREFERENCE {
        if !features.supports(tier) {
            continue;
        }
        if let Some(engine) = engine_tier_in_root(engine_root, tier) {
            // The canonical file must resolve inside this exact engine tree.
            let canonical = engine.executable.canonicalize().ok()?;
            let relative = tier_path(tier);
            if canonical == canonical_root.join(&relative) {
                return Some(engine);
            }
        }
    }
    None
}

pub fn engine_tier_in_root(engine_root: &Path, tier: CpuTier) -> Option<BundledEngine> {
    let expected = engine_root.join(tier_path(tier));
    let selected = crate::local_selection(&expected).ok()?;
    let canonical_root = engine_root.canonicalize().ok()?;
    (selected == canonical_root.join(tier_path(tier)))
        .then_some(BundledEngine { tier, executable: expected })
}

fn tier_path(tier: CpuTier) -> PathBuf {
    let base = Path::new("crispasr");
    match tier.directory() {
        Some(directory) => base.join(directory).join(engine_file_name()),
        None => base.join(engine_file_name()),
    }
}

/// Installed engines below `failed` that this CPU supports, most capable first.
pub fn fallback_in_root(engine_root: &Path, failed: &Path) -> Vec<BundledEngine> {
    let Ok(canonical_root) = engine_root.canonicalize() else {
        return Vec::new();
    };
    let Ok(failed) = failed.canonicalize() else {
        return Vec::new();
    };
    let Some(failed_tier) = CpuTier::PREFERENCE.iter().copied().find(|tier| {
        failed == canonical_root.join(tier_path(*tier))
    }) else {
        return Vec::new();
    };
    let features = CpuFeatures::detect();
    CpuTier::PREFERENCE
        .iter()
        .copied()
        .filter(|tier| *tier < failed_tier && features.supports(*tier))
        .filter_map(|tier| engine_tier_in_root(engine_root, tier))
        .collect()
}

pub fn bundled_engine(host: &Path, features: CpuFeatures) -> Option<BundledEngine> {
    let host = host.canonicalize().ok()?;
    let root = host.parent()?;
    engine_in_root(root, features)
}

/// [`bundled_engine`] for the running application.
pub fn bundled_engine_choice() -> Option<BundledEngine> {
    let host = std::env::current_exe().ok()?;
    bundled_engine(&host, CpuFeatures::detect())
}

/// Installed bundled engines below `failed` that this CPU supports, most capable
/// first.
///
/// The capability check picks a tier, but the engine's own startup guard is the
/// final authority on what it can execute. If the chosen engine refuses this CPU
/// anyway, recognition continues on the next lower installed tier instead of
/// failing outright. Only a path inside the package's own `crispasr/` tree
/// qualifies, so an external engine the user selected is never replaced.
pub fn fallback_engines(failed: &Path) -> Vec<BundledEngine> {
    let Ok(failed) = failed.canonicalize() else {
        return Vec::new();
    };
    let Some((crispasr_root, _failed_tier)) = bundled_tier(&failed) else {
        return Vec::new();
    };
    let Some(engine_root) = crispasr_root.parent() else {
        return Vec::new();
    };
    fallback_in_root(engine_root, &failed)
}

/// Where an executable sits in the package's engine layout, if it does at all.
fn bundled_tier(executable: &Path) -> Option<(PathBuf, CpuTier)> {
    if executable.file_name()?.to_str()? != engine_file_name() {
        return None;
    }
    let parent = executable.parent()?;
    let parent_name = parent.file_name()?.to_str()?;
    if parent_name == "crispasr" {
        return Some((parent.to_path_buf(), CpuTier::Baseline));
    }
    let tier = CpuTier::PREFERENCE
        .iter()
        .copied()
        .find(|tier| tier.directory() == Some(parent_name))?;
    let root = parent.parent()?;
    (root.file_name()?.to_str()? == "crispasr").then(|| (root.to_path_buf(), tier))
}

fn engine_file_name() -> String {
    format!("crispasr{}", std::env::consts::EXE_SUFFIX)
}

/// An instruction-set mismatch reported by the engine's own startup guard.
///
/// CrispASR refuses to run a build whose compiled-in instructions the host
/// lacks, because the alternative is an illegal-instruction fault at the first
/// compute step. That is a property of the machine, not of the chosen model, so
/// the application must not offer "choose a model or retry" as the remedy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CpuIsaRefusal {
    /// Instruction sets the engine build emits, when it named them.
    pub required: Option<String>,
    /// Instruction sets the host lacks, when the engine named them.
    pub missing: Option<String>,
}

/// Recognise the engine's instruction-set refusal in its diagnostic output.
///
/// Two shapes exist at the pinned revision:
///
/// * a normal build names the sets it emits and the sets the host lacks;
/// * a dynamic-backend build can only report that no CPU backend registered,
///   because the CPU module itself refused to load.
///
/// Any other engine failure is left alone, so a damaged model still gets the
/// ordinary retry advice.
pub fn cpu_isa_refusal(diagnostic: &str) -> Option<CpuIsaRefusal> {
    // "this build was compiled for AVX512F/AVX2/FMA/F16C/AVX, but this CPU
    //  lacks: AVX512F (host CPU is missing instructions this build emits)."
    if let Some((_, rest)) = diagnostic.split_once("this build was compiled for ")
        && let Some((required, rest)) = rest.split_once(", but this CPU lacks: ")
    {
        let missing = rest
            .split_once(" (")
            .map_or(rest, |(names, _note)| names)
            .trim();
        return Some(CpuIsaRefusal {
            required: Some(required.trim().to_owned()),
            missing: Some(missing.to_owned()),
        });
    }

    // Dynamic-backend builds cannot describe the sets: the CPU module never
    // loaded, so its feature list is unavailable.
    const BACKEND_REFUSALS: [&str; 2] = [
        "no CPU ggml backend registered",
        "no CPU ggml backend could be initialised",
    ];
    if BACKEND_REFUSALS
        .iter()
        .any(|marker| diagnostic.contains(marker))
    {
        return Some(CpuIsaRefusal {
            required: None,
            missing: None,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package tree with a host executable and the requested engine variants.
    /// Each variant holds a real file so `local_selection` sees a regular file.
    fn package(variants: &[CpuTier]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("utterlane.exe"), b"MZ").unwrap();
        let bundle = root.path().join("crispasr");
        std::fs::create_dir_all(&bundle).unwrap();
        for tier in variants {
            let directory = match tier.directory() {
                Some(directory) => {
                    let path = bundle.join(directory);
                    std::fs::create_dir_all(&path).unwrap();
                    path
                }
                None => bundle.clone(),
            };
            std::fs::write(directory.join(engine_file_name()), b"MZ").unwrap();
        }
        root
    }

    fn haswell() -> CpuFeatures {
        CpuFeatures::from_names(&["AVX", "AVX2", "FMA", "F16C", "BMI2"])
    }

    fn skylake_x() -> CpuFeatures {
        CpuFeatures::from_names(&["AVX", "AVX2", "FMA", "F16C", "BMI2", "AVX512F"])
    }

    #[test]
    fn detection_prefers_the_most_capable_installed_variant() {
        let root = package(&[CpuTier::Baseline, CpuTier::Avx2, CpuTier::Avx512]);
        let host = root.path().join("utterlane.exe");

        let choice = bundled_engine(&host, skylake_x()).expect("avx512 engine");
        assert_eq!(choice.tier, CpuTier::Avx512);
        assert!(
            choice.executable.ends_with("crispasr/avx512/crispasr.exe")
                || choice
                    .executable
                    .ends_with("crispasr\\avx512\\crispasr.exe")
        );

        let choice = bundled_engine(&host, haswell()).expect("avx2 engine");
        assert_eq!(choice.tier, CpuTier::Avx2);
        assert!(
            choice.executable.ends_with("avx2/crispasr.exe")
                || choice.executable.ends_with("avx2\\crispasr.exe")
        );

        let choice = bundled_engine(&host, CpuFeatures::default()).expect("baseline engine");
        assert_eq!(choice.tier, CpuTier::Baseline);
        assert_eq!(
            choice.executable,
            root.path()
                .canonicalize()
                .unwrap()
                .join("crispasr")
                .join(engine_file_name())
        );
    }

    #[test]
    fn a_missing_variant_is_skipped_instead_of_failing() {
        // An AVX-512 package that was copied without its baseline directory, on a
        // machine that cannot run AVX-512: there is nothing usable here.
        let root = package(&[CpuTier::Avx512]);
        let host = root.path().join("utterlane.exe");
        assert!(bundled_engine(&host, haswell()).is_none());

        // With only the baseline present, a capable machine keeps the compatible
        // engine rather than claiming a variant that is not installed.
        let root = package(&[CpuTier::Baseline]);
        let host = root.path().join("utterlane.exe");
        let choice = bundled_engine(&host, skylake_x()).expect("baseline engine");
        assert_eq!(choice.tier, CpuTier::Baseline);
    }

    #[test]
    fn an_empty_variant_directory_is_skipped() {
        let root = package(&[CpuTier::Baseline, CpuTier::Avx2]);
        std::fs::remove_file(
            root.path()
                .join("crispasr")
                .join("avx2")
                .join(engine_file_name()),
        )
        .unwrap();
        let host = root.path().join("utterlane.exe");
        let choice = bundled_engine(&host, haswell()).expect("baseline engine");
        assert_eq!(choice.tier, CpuTier::Baseline);
    }

    #[test]
    fn a_cpu_without_avx2_gets_the_baseline_even_when_higher_tiers_are_installed() {
        let root = package(&[CpuTier::Baseline, CpuTier::Avx2, CpuTier::Avx512]);
        let host = root.path().join("utterlane.exe");
        let choice = bundled_engine(&host, CpuFeatures::from_names(&["AVX", "FMA", "F16C"]))
            .expect("baseline engine");
        assert_eq!(choice.tier, CpuTier::Baseline);
    }

    #[test]
    fn tier_requirements_match_the_build_flags() {
        assert!(CpuFeatures::default().supports(CpuTier::Baseline));
        assert_eq!(CpuTier::Baseline.requires(), &[] as &[&str]);

        // The avx2 tier is ggml's "haswell" build: /arch:AVX2 plus BMI2.
        let partial = CpuFeatures::from_names(&["AVX", "AVX2", "FMA", "F16C"]);
        assert!(!partial.supports(CpuTier::Avx2));
        assert_eq!(partial.missing(CpuTier::Avx2), vec!["BMI2"]);
        assert!(haswell().supports(CpuTier::Avx2));

        // AVX-512F alone is not enough: the avx512 build also emits the avx2 set.
        let f_only = CpuFeatures::from_names(&["AVX512F"]);
        assert!(!f_only.supports(CpuTier::Avx512));
        assert!(skylake_x().supports(CpuTier::Avx512));
        assert_eq!(skylake_x().missing(CpuTier::Avx512), Vec::<&str>::new());
    }

    #[test]
    fn the_shipped_isa_refusal_is_recognised() {
        // Captured verbatim from the 0.31.2 package on an i7-12700H.
        let diagnostic = "error: this build was compiled for AVX512F/AVX2/FMA/F16C/AVX, but this CPU lacks: AVX512F (host CPU is missing instructions this build emits).\n       Running it would crash with an illegal instruction at the first\n       compute step. Use the '-legacy' release artifact instead (e.g.\n       crispasr-windows-x86_64-cpu-legacy.zip \u{2014} generic x86-64 baseline\n       for CPUs without AVX2/FMA), or build from source on this machine.\n";
        let refusal = cpu_isa_refusal(diagnostic).expect("instruction-set refusal");
        assert_eq!(
            refusal.required.as_deref(),
            Some("AVX512F/AVX2/FMA/F16C/AVX")
        );
        assert_eq!(refusal.missing.as_deref(), Some("AVX512F"));
    }

    #[test]
    fn a_dynamic_backend_refusal_is_recognised_without_naming_sets() {
        let diagnostic = "crispasr: no CPU ggml backend registered \u{2014} the libggml-cpu module(s) shipped next to this binary were either not found or refused because this host's CPU lacks the instruction-set features they were built for.";
        let refusal = cpu_isa_refusal(diagnostic).expect("instruction-set refusal");
        assert_eq!(refusal.required, None);
        assert_eq!(refusal.missing, None);
    }

    #[test]
    fn a_refusing_engine_falls_back_to_the_next_installed_lower_tier() {
        let root = package(&[CpuTier::Baseline, CpuTier::Avx2, CpuTier::Avx512]);
        let bundle = root.path().canonicalize().unwrap().join("crispasr");

        let fallbacks = fallback_engines(&bundle.join("avx512").join(engine_file_name()));
        assert_eq!(
            fallbacks
                .iter()
                .map(|choice| choice.tier)
                .collect::<Vec<_>>(),
            vec![CpuTier::Avx2, CpuTier::Baseline]
        );

        let fallbacks = fallback_engines(&bundle.join("avx2").join(engine_file_name()));
        assert_eq!(
            fallbacks
                .iter()
                .map(|choice| choice.tier)
                .collect::<Vec<_>>(),
            vec![CpuTier::Baseline]
        );

        // The baseline is the floor, and nothing outside the bundle is replaced.
        assert!(fallback_engines(&bundle.join(engine_file_name())).is_empty());
        assert!(fallback_engines(&root.path().join("external-crispasr.exe")).is_empty());
    }

    #[test]
    fn an_ordinary_model_failure_is_not_an_instruction_set_refusal() {
        let diagnostic =
            "error: failed to load model from 'C:\\models\\broken.gguf': invalid magic";
        assert_eq!(cpu_isa_refusal(diagnostic), None);
    }
}
