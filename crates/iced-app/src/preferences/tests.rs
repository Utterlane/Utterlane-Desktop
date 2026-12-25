use super::*;
use std::fs;
use tempfile::tempdir;

fn render_onboarding_guide(preferences: &Preferences) -> (Vec<String>, Vec<u8>) {
    use iced::advanced::renderer::Headless;
    use iced::advanced::{Layout, layout, mouse, renderer, widget::Tree};

    let mut state = crate::workspace::ViewState {
        page: crate::workspace::Page::Guide,
        width: 1200.,
        ..Default::default()
    };
    state.guide.go_to(2);
    let words = crate::surfaces::surface_words(
        crate::workspace::page_with_preferences(&state, Some(preferences), false)
            .map(crate::app::Message::Workspace),
    );
    let mut element = crate::workspace::page_with_preferences(&state, Some(preferences), false)
        .map(crate::app::Message::Workspace);
    let size = iced::Size::new(1200., 900.);
    let mut renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(15.));
    let mut tree = Tree::new(element.as_widget());
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, size),
    );
    let theme = crate::workspace::theme(false);
    element.as_widget().draw(
        &tree,
        &mut renderer,
        &theme,
        &renderer::Style { text_color: theme.palette().text },
        Layout::new(&node),
        mouse::Cursor::Unavailable,
        &iced::Rectangle::with_size(size),
    );
    let pixels = renderer.screenshot(iced::Size::new(1200, 900), 1., iced::Color::WHITE);
    (words, pixels)
}

fn prepare_onboarding_transfer(preferences: &mut Preferences, root: &std::path::Path) {
    preferences.observe(&options(true, &[]));
    preferences.set_model_catalog(crate::models::catalog(root).unwrap());
    assert!(!preferences.model_cards().is_empty(), "fixture needs a model card");
    preferences.record_transfer(TransferStage::Preparing);
    preferences.record_model_progress(crate::models::Progress::Transferring { bytes: 4, total: 4 });
}

fn differing_pixels(first: &[u8], second: &[u8]) -> usize {
    assert_eq!(first.len(), second.len());
    first
        .chunks_exact(4)
        .zip(second.chunks_exact(4))
        .filter(|(left, right)| left != right)
        .count()
}

#[test]
fn diagnostics_report_excludes_private_event_payloads_and_keeps_the_reviewed_snapshot() {
    let mut prefs = Preferences::default();
    let private = r"C:\Private\spoken words and clipboard".to_owned();
    prefs.observe(&Update::Ready);
    prefs.observe(&Update::Notice(private.clone()));
    prefs.observe(&Update::Catalog {
        completed: vec![],
        queue: vec![(
            format!("file-{private}"),
            private.clone(),
            format!("Pending retry · {private}"),
        )],
    });
    prefs.show(Section::Engine);
    prefs
        .update(Message::ReviewDiagnostics, Path::new("."))
        .unwrap();
    let Ok(Effect::CopyDiagnostics(first)) = prefs.update(Message::CopyDiagnostics, Path::new("."))
    else {
        panic!("expected a reviewed report")
    };
    assert!(first.contains("Import #1") && first.contains("ERROR") && !first.contains("Private"));
    prefs.record_transfer(TransferStage::Preparing);
    prefs.record_model_progress(crate::models::Progress::Transferring { bytes: 1, total: 3 });
    prefs.record_model_progress(crate::models::Progress::Transferring { bytes: 3, total: 3 });
    prefs.record_model_progress(crate::models::Progress::Verifying);
    prefs.record_transfer(TransferStage::CheckingCompatibility);
    prefs.record_transfer(TransferStage::Selected);
    prefs
        .update(
            Message::ReadDiagnostics(text_editor::Action::Edit(text_editor::Edit::Paste(
                std::sync::Arc::new(private.clone()),
            ))),
            Path::new("."),
        )
        .unwrap();
    prefs
        .update(
            Message::ReadDiagnostics(text_editor::Action::SelectAll),
            Path::new("."),
        )
        .unwrap();
    let Ok(Effect::CopyDiagnostics(selected)) =
        prefs.update(Message::CopyDiagnosticSelection, Path::new("."))
    else {
        panic!("expected Copy from a selection")
    };
    assert_eq!(selected.trim_end(), first.trim_end());
    let Ok(Effect::ExportDiagnostics(exported)) =
        prefs.update(Message::ExportDiagnostics, Path::new("."))
    else {
        panic!("expected an explicit export")
    };
    assert_eq!(exported, first);
    prefs
        .update(Message::ReviewDiagnostics, Path::new("."))
        .unwrap();
    let Ok(Effect::CopyDiagnostics(latest)) =
        prefs.update(Message::CopyDiagnostics, Path::new("."))
    else {
        panic!("expected refreshed report")
    };
    assert_eq!(latest.matches("Transferring model").count(), 1);
    assert!(latest.contains("Verifying model") && latest.contains("Selection saved"));
    assert!(latest.contains("Checking speech compatibility"));
    prefs.show(Section::General);
    assert!(
        prefs
            .update(Message::CopyDiagnostics, Path::new("."))
            .is_err()
    );
}

fn options(writable: bool, words: &[(&str, &str)]) -> Update {
    options_with_model(writable, None, words)
}

fn options_with_model(writable: bool, model: Option<PathBuf>, words: &[(&str, &str)]) -> Update {
    Update::Options {
        writable,
        history: true,
        job_store: true,
        engine: None,
        model,
        mic: None,
        vocabulary: words
            .iter()
            .map(|(h, w)| (h.to_string(), w.to_string()))
            .collect(),
    }
}

const COHERE_2B_GUIDANCE: &str = "14 languages with automatic detection. Working memory is not measured by Utterlane; choose a quantization by its listed file size and available memory.";
const COHERE_NANO_GUIDANCE: &str = "14 languages with automatic detection. Smaller and lighter than the 2B model; working memory is not measured by Utterlane.";

fn guide_model_words(prefs: &Preferences) -> Vec<String> {
    let mut state = crate::workspace::ViewState {
        page: crate::workspace::Page::Guide,
        width: 1200.,
        ..Default::default()
    };
    state.guide.go_to(2);
    let view = crate::workspace::page_with_preferences(&state, Some(prefs), false)
        .map(crate::app::Message::Workspace);
    crate::surfaces::surface_words(view)
}

#[test]
fn settings_and_guide_render_both_cohere_families_with_guidance_and_unknown_ram() {
    let root = tempdir().unwrap();
    let rows = crate::models::catalog(root.path()).unwrap();
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.set_model_catalog(rows.clone());
    prefs.show(Section::Models);
    let settings =
        crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    for (title, family, guidance) in [
        (
            "Cohere Transcribe 2",
            "cohere-transcribe-2",
            COHERE_2B_GUIDANCE,
        ),
        (
            "Cohere Transcribe 2 Nano",
            "cohere-transcribe-2-nano",
            COHERE_NANO_GUIDANCE,
        ),
    ] {
        assert!(
            settings.iter().any(|word| word == title),
            "{title} missing from Settings: {settings:?}"
        );
        assert_eq!(
            settings.iter().filter(|word| *word == guidance).count(),
            1,
            "one guidance line for {title}"
        );
        let card = prefs
            .model_cards()
            .into_iter()
            .find(|card| card.key == family)
            .unwrap();
        assert_eq!(card.guidance.as_deref(), Some(guidance));
        assert_eq!(card.enabled, None);
        assert_eq!(card.selected, format!("{family}-q4_k"));
        assert!(card.variants.iter().all(|variant| !variant.ready));
        assert!(
            card.variants
                .iter()
                .all(|variant| variant.ram_mib.is_none() && !variant.ram_measured)
        );
    }
    assert!(
        settings
            .iter()
            .filter(|word| word.contains("RAM not measured"))
            .count()
            >= 2
    );
    let cards = prefs.model_cards();
    assert_eq!(cards.first().unwrap().key, "parakeet-ultra");
    assert_eq!(cards.first().unwrap().title, "Moondream Parakeet Ultra");
    let mut default = Preferences::default();
    default.observe(&options(true, &[]));
    default.set_model_catalog(rows.clone());
    let default_guide = guide_model_words(&default);
    assert!(
        default_guide
            .iter()
            .any(|word| word == "Moondream Parakeet Ultra")
    );
    assert!(
        !default_guide
            .iter()
            .any(|word| word == "Cohere Transcribe 2" || word == "Cohere Transcribe 2 Nano")
    );

    for (id, title, guidance, other) in [
        (
            "cohere-transcribe-2-q4_k",
            "Cohere Transcribe 2",
            COHERE_2B_GUIDANCE,
            "Cohere Transcribe 2 Nano",
        ),
        (
            "cohere-transcribe-2-nano-q6_k",
            "Cohere Transcribe 2 Nano",
            COHERE_NANO_GUIDANCE,
            "Cohere Transcribe 2",
        ),
    ] {
        let path = rows
            .iter()
            .find(|row| row.id == id)
            .unwrap()
            .expected_path
            .clone();
        let mut selected = Preferences::default();
        selected.observe(&options_with_model(true, Some(path), &[]));
        selected.set_model_catalog(rows.clone());
        selected.show(Section::Models);
        let settings =
            crate::surfaces::surface_words(selected.view().map(crate::app::Message::Preferences));
        let guide = guide_model_words(&selected);
        for words in [&settings, &guide] {
            assert!(
                words.iter().any(|word| word == title),
                "{title} missing: {words:?}"
            );
            assert_eq!(
                words.iter().filter(|word| *word == guidance).count(),
                1,
                "{title} must show one shared guidance line"
            );
            assert!(words.iter().any(|word| word.contains("RAM not measured")));
        }
        assert!(!guide.iter().any(|word| word == other));
    }
}

#[test]
fn synthetic_catalog_family_flows_to_settings_and_guide_without_a_second_list() {
    let root = tempdir().unwrap();
    let mut rows = crate::models::catalog(root.path()).unwrap();
    let expected_path = root.path().join("models/synthetic-family-q4_k.gguf");
    rows.push(CatalogEntry {
        id: "synthetic-family-q4_k".into(),
        label: "Synthetic Test Family Q4_K".into(),
        family: "synthetic-family".into(),
        family_name: "Synthetic Test Family".into(),
        quant: "q4_k".into(),
        remote_name: "synthetic-family-q4_k.gguf".into(),
        bytes: Some(1_000_000),
        sha256: Some("a".repeat(64)),
        source:
            "https://huggingface.co/synthetic/family/resolve/0123456/synthetic-family-q4_k.gguf"
                .into(),
        license: Some("Test-License".into()),
        ram_mib: None,
        ram_measured: false,
        guidance: Some("Synthetic family guidance from the shared catalog.".into()),
        kind: Some(local_asr::ModelKind::Speech),
        user_added: false,
        repo_id: Some("synthetic/family".into()),
        revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
        expected_path: expected_path.clone(),
        architecture: None,
        preferred: false,
    });
    let mut prefs = Preferences::default();
    prefs.observe(&options_with_model(true, Some(expected_path), &[]));
    prefs.set_model_catalog(rows);
    prefs.show(Section::Models);
    let settings =
        crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    let guide = guide_model_words(&prefs);
    for words in [&settings, &guide] {
        assert!(
            words.iter().any(|word| word == "Synthetic Test Family"),
            "{words:?}"
        );
        assert!(
            words
                .iter()
                .any(|word| word == "Speech recognition · Test-License")
        );
        assert_eq!(
            words
                .iter()
                .filter(|word| *word == "Synthetic family guidance from the shared catalog.")
                .count(),
            1
        );
        assert!(words.iter().any(|word| word.contains("RAM not measured")));
    }
}

#[test]
fn managed_engine_source_uses_actual_source_and_clears_pointer_with_use_bundled_engine() {
    use utterlane_controller::service::{EngineSummary, Update};

    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.bundled_engine = true;
    prefs.observe(&options(true, &[]));
    prefs.observe(&Update::EngineSummary(EngineSummary {
        status: local_asr::engine::ActiveEngineStatus {
            source: local_asr::engine::EngineSource::Managed {
                engine_id: "engine-managed".into(),
            },
            identity: Some(local_asr::engine::EngineIdentity {
                schema: 1,
                engine_id: "engine-managed".into(),
                version: "CrispASR 2.0".into(),
                crispasr_revision: "a".repeat(40),
                ggml_revision: "b".repeat(40),
                platform: local_asr::engine::current_platform().into(),
                min_app_version: "0.50.0".into(),
                files: Vec::new(),
            }),
            root: Some(PathBuf::from("C:/Data/engines/engine-managed")),
            executable: Some(PathBuf::from("C:/Data/engines/engine-managed/crispasr/crispasr.exe")),
        },
    }));
    prefs.show(Section::Engine);
    let words = crate::surfaces::surface_words(
        prefs.view().map(crate::app::Message::Preferences),
    );
    assert!(
        words.iter().any(|word| word.contains("Installed separately")),
        "managed engine source must be labeled as installed separately: {words:?}"
    );
    assert!(
        words.iter().any(|word| word.contains("CrispASR 2.0")),
        "managed engine version must remain visible: {words:?}"
    );
    assert!(
        !words.iter().any(|word| word == "Utterlane’s bundled CrispASR"),
        "managed engine must not be mislabeled as the packaged engine: {words:?}"
    );
    assert!(
        matches!(
            prefs.update(Message::UseBundledEngine, root),
            Ok(Effect::Request(Request::UseBundledEngine { request_id: 1 }))
        ),
        "active managed engine must clear the managed pointer through UseBundledEngine"
    );
}

#[test]
fn external_engine_with_managed_pointer_bundled_action_still_clears_pointer() {
    use utterlane_controller::service::{EngineSummary, Update};

    let root = Path::new(".");
    let external = PathBuf::from("C:/External/crispasr.exe");
    let mut prefs = Preferences::default();
    prefs.bundled_engine = true;
    let mut external_options = options(true, &[]);
    if let Update::Options { engine, .. } = &mut external_options {
        *engine = Some(external.clone());
    }
    prefs.observe(&external_options);
    prefs.observe(&Update::EngineSummary(EngineSummary {
        status: local_asr::engine::ActiveEngineStatus {
            source: local_asr::engine::EngineSource::External,
            identity: None,
            root: Some(external.parent().unwrap().to_path_buf()),
            executable: Some(external.clone()),
        },
    }));
    // A managed engine directory remains installed behind the external selection.
    prefs.managed_engine_present = true;
    prefs.show(Section::Engine);
    let words = crate::surfaces::surface_words(
        prefs.view().map(crate::app::Message::Preferences),
    );
    assert!(
        words.iter().any(|word| word.starts_with("External ·")),
        "external engine selection must be labeled external: {words:?}"
    );
    assert!(
        !words.iter().any(|word| word == "Utterlane’s bundled CrispASR"),
        "external engine must not be mislabeled as the packaged engine: {words:?}"
    );
    assert!(
        matches!(
            prefs.update(Message::UseBundledEngine, root),
            Ok(Effect::Request(Request::UseBundledEngine { request_id: 1 }))
        ),
        "bundled action with an installed managed pointer must route through pointer clearing"
    );
}

#[test]
fn engine_and_speech_model_controls_request_independent_actions() {
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    let root = Path::new(".");
    assert!(matches!(prefs.update(Message::PickModel, root), Ok(Effect::PickModel)));
    assert!(matches!(prefs.update(Message::PickEngine, root), Ok(Effect::PickEngine)));
    assert!(matches!(
        prefs.update(Message::UseBundledEngine, root),
        Ok(Effect::Request(Request::SelectEngine(None)))
    ));
}

#[test]
fn local_model_storage_cancel_never_submits_and_a_choice_submits_once() {
    use crate::models::{LocalKind, LocalModel, Storage};

    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    let root = Path::new(".");
    let path = PathBuf::from("local.gguf");
    let model = LocalModel { kind: LocalKind::CustomSpeech, path: path.clone() };
    prefs.offer_model_storage(model.clone());
    assert!(matches!(prefs.update(Message::CancelModelImport, root), Ok(Effect::None)));
    assert!(matches!(prefs.update(Message::ModelStorage(Storage::Copy), root), Ok(Effect::None)));
    assert!(prefs.model.is_none());

    prefs.offer_model_storage(model);
    assert!(matches!(
        prefs.update(Message::ModelStorage(Storage::Reference), root),
        Ok(Effect::ImportLocal(selected, Storage::Reference)) if selected.path == path
    ));
    assert!(matches!(prefs.update(Message::ModelStorage(Storage::Reference), root), Ok(Effect::None)));
    assert!(prefs.model.is_none(), "selection must wait for the controller");
}

#[test]
fn open_hud_at_launch_defaults_on_and_remembers_being_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(storage::FILE);
    std::fs::write(&path, br#"{"collapse_hud":false,"animate_hud":false}"#).unwrap();
    let mut prefs = Preferences::load(root).unwrap();
    assert!(prefs.open_hud_at_launch());
    prefs.update(Message::OpenHudAtLaunch(false), root).unwrap();
    prefs.update(Message::Theme(ThemeChoice::Dark), root).unwrap();
    let reopened = Preferences::load(root).unwrap();
    assert!(!reopened.open_hud_at_launch());
    assert!(!reopened.collapse_hud());
    assert_eq!(reopened.appearance(), Some(true));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(saved.get("animate_hud").is_none());
}

#[test]
fn appearance_and_hud_size_survive_restart_without_touching_controller_settings() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let service = root.join("settings.json");
    fs::write(&service, b"service owns this file").unwrap();
    let mut prefs = Preferences::load(root).unwrap();
    assert_eq!(prefs.appearance(), None);
    assert_eq!(prefs.hud_scale(), 1.0);
    assert!(prefs.collapse_hud());
    prefs
        .update(Message::Theme(ThemeChoice::Dark), root)
        .unwrap();
    prefs.update(Message::HudScale(175), root).unwrap();
    prefs.update(Message::CollapseHud(false), root).unwrap();
    let reopened = Preferences::load(root).unwrap();
    assert_eq!(reopened.appearance(), Some(true));
    assert_eq!(reopened.hud_scale(), 1.75);
    assert!(!reopened.collapse_hud());
    assert_eq!(fs::read(service).unwrap(), b"service owns this file");
}

#[test]
fn mac_hud_bar_sizes_survive_restart_independently_and_reject_invalid_geometry() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(storage::FILE), br#"{"collapse_hud":false}"#).unwrap();
    let mut prefs = Preferences::load(root).unwrap();
    assert_eq!(prefs.mac_hud_bar_size("Lecture"), [540., 40.]);
    assert_eq!(prefs.mac_hud_bar_size("Dictation"), [400., 40.]);
    prefs.save_mac_hud_bar("Dictation", [480.5, 58.], root).unwrap();
    prefs.save_mac_hud_bar("Lecture", [640., 72.], root).unwrap();
    assert!(prefs.save_mac_hud_bar("Dictation", [f64::NAN, 55.], root).is_err());
    let prefs = Preferences::load(root).unwrap();
    assert_eq!(prefs.mac_hud_bar_size("Dictation"), [480.5, 58.]);
    assert_eq!(prefs.mac_hud_bar_size("Lecture"), [640., 72.]);
    assert_eq!(prefs.mac_hud_bar_size("Notes"), [400., 40.]);
    assert!(!prefs.collapse_hud());
}

#[test]
fn hud_menu_steps_through_saved_presets_without_wrapping() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut prefs = Preferences::load(root).unwrap();
    for (current, down, up) in [
        (50, None, Some(55)),
        (100, Some(90), Some(120)),
        (175, Some(150), Some(200)),
        (300, Some(250), None),
    ] {
        prefs.update(Message::HudScale(current), root).unwrap();
        assert_eq!(prefs.next_hud_scale(false), down);
        assert_eq!(prefs.next_hud_scale(true), up);
    }
    let smaller = prefs.next_hud_scale(false).unwrap();
    prefs.update(Message::HudScale(smaller), root).unwrap();
    assert_eq!(Preferences::load(root).unwrap().hud_scale(), 2.5);
}

#[test]
fn fallback_after_bad_load_never_replaces_unrecognized_or_broken_preferences() {
    for contents in [
        "{",
        r#"{"appearance":"dark","hud_percent":9999}"#,
        r#"{"appearance":"light","hud_percent":100,"future_option":true}"#,
    ] {
        let dir = tempdir().unwrap();
        let path = dir.path().join(storage::FILE);
        fs::write(&path, contents).unwrap();
        assert!(Preferences::load(dir.path()).is_err());
        let mut prefs = Preferences::default();
        assert!(
            prefs
                .update(Message::Theme(ThemeChoice::Dark), dir.path())
                .is_err()
        );
        assert_eq!(prefs.appearance(), None);
        assert_eq!(fs::read_to_string(path).unwrap(), contents);
    }
}

#[test]
fn stale_ui_instance_cannot_overwrite_newer_preferences() {
    let dir = tempdir().unwrap();
    let mut a = Preferences::load(dir.path()).unwrap();
    let mut b = Preferences::load(dir.path()).unwrap();
    a.update(Message::HudScale(55), dir.path()).unwrap();
    assert!(
        b.update(Message::Theme(ThemeChoice::Light), dir.path())
            .is_err()
    );
    assert_eq!(Preferences::load(dir.path()).unwrap().hud_scale(), 0.55);
}

#[test]
fn duplicate_correction_stays_in_editor_and_late_ack_never_clears_newer_typing() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[("utter lane", "Utterlane")]));
    prefs
        .update(Message::Heard("Utter Lane".into()), root)
        .unwrap();
    prefs
        .update(Message::Written("Something else".into()), root)
        .unwrap();
    assert!(prefs.update(Message::SaveCorrection, root).is_err());
    assert_eq!(prefs.heard, "Utter Lane");
    prefs
        .update(Message::Heard("new phrase".into()), root)
        .unwrap();
    assert!(matches!(
        prefs.update(Message::SaveCorrection, root).unwrap(),
        Effect::Request(Request::SaveCorrection { submission: 1, original: None, .. })
    ));
    prefs
        .update(Message::Written("Newer typing".into()), root)
        .unwrap();
    prefs.observe(&options(true, &[("utter lane", "Utterlane"), ("new phrase", "Something else")]));
    prefs.observe(&Update::CorrectionSaved { submission: 1, applied: true });
    assert_eq!(prefs.written, "Newer typing");
    prefs.update(Message::SaveCorrection, root).unwrap();
    prefs.observe(&Update::CorrectionSaved { submission: 2, applied: true });
    assert!(prefs.heard.is_empty() && prefs.written.is_empty());
}

#[test]
fn rejected_replace_keeps_the_original_identity_and_draft() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[("old name", "Original"), ("other", "Other")]));
    let original = ("old name".to_owned(), "Original".to_owned());
    prefs.update(Message::EditCorrection(original.clone()), root).unwrap();
    prefs.update(Message::Heard("OTHER".into()), root).unwrap();
    assert!(prefs.update(Message::SaveCorrection, root).is_err());
    assert_eq!(prefs.correction_focus, Some(view::CORRECTION_HEARD));
    prefs.update(Message::Heard("new name".into()), root).unwrap();
    assert!(matches!(
        prefs.update(Message::SaveCorrection, root).unwrap(),
        Effect::Request(Request::SaveCorrection { original: Some(rule), heard, submission: 1, .. })
            if rule == original && heard == "new name"
    ));
    assert_eq!(prefs.correction_focus, None, "submission must leave the current focus alone");
    prefs.observe(&Update::CorrectionSaved { submission: 1, applied: false });
    assert_eq!(prefs.correction_original, Some(original));
    assert_eq!(prefs.heard, "new name");
    assert_eq!(prefs.written, "Original");
    assert!(prefs.correction_error.is_some());
}

#[test]
fn device_refresh_uses_confirmed_audio_or_text_and_ignores_unsaved_consent() {
    use utterlane_desktop::retention::{RetentionPolicy, RetentionWindow::OneHour};

    let root = Path::new(".");
    let mut prefs = Preferences::default();
    let mut service_options = options(true, &[]);
    if let Update::Options { history, .. } = &mut service_options {
        *history = false;
    }
    prefs.observe(&service_options);
    assert!(
        prefs.update(Message::RefreshInputs, root).is_err(),
        "No policy confirmed yet"
    );
    let off = RetentionPolicy {
        text: None,
        audio: None,
        audio_format: Default::default(),
        import_max_seconds: None,
        import_max_mb: None,
    };
    prefs.observe(&Update::RetentionPolicy(off));
    let effect = prefs
        .update(Message::Retention(RetentionMessage::Audio(true)), root)
        .unwrap();
    let Effect::Request(Request::RetentionPolicy {
        policy: requested,
        revision,
    }) = effect
    else {
        panic!("expected an autosave request")
    };
    assert_eq!(
        requested,
        RetentionPolicy {
            audio: Some(OneHour),
            ..off
        }
    );
    assert!(
        prefs.update(Message::RefreshInputs, root).is_err(),
        "An unconfirmed autosave cannot enable device discovery"
    );
    prefs.observe(&Update::RetentionPolicy(requested));
    prefs.observe(&Update::RetentionPolicySaved {
        revision,
        result: Ok(requested),
    });
    assert!(!prefs.retention.dirty);
    for policy in [
        requested,
        RetentionPolicy {
            text: Some(OneHour),
            ..off
        },
    ] {
        prefs.observe(&Update::RetentionPolicy(policy));
        assert!(matches!(
            prefs.update(Message::RefreshInputs, root),
            Ok(Effect::Request(Request::RefreshInputs))
        ));
    }
    prefs.observe(&Update::RetentionPolicy(off));
    assert!(
        prefs.update(Message::RefreshInputs, root).is_err(),
        "A previously allowed refresh must stop after opt-out"
    );
    for (mode, allowed) in [("Lecture", true), ("Dictation", false)] {
        prefs.observe(&Update::Capture {
            mode: mode.into(),
            active: false,
            can_start: false,
            ready_to_capture: false,
            can_stop: false,
            can_edit_notes: false,
            status: String::new(),
        });
        assert_eq!(
            matches!(
                prefs.update(Message::RefreshInputs, root),
                Ok(Effect::Request(Request::RefreshInputs))
            ),
            allowed,
            "Device discovery must follow the active capture mode, including captions-only Lecture"
        );
    }
}

#[test]
fn microphone_picker_uses_confirmed_unambiguous_sources_and_guards_capture() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.observe(&Update::Inputs(vec![
        "USB".into(),
        "Twin".into(),
        "Twin".into(),
    ]));
    let capture = |editable| Update::Capture {
        mode: "Dictation".into(),
        active: false,
        can_start: editable,
        ready_to_capture: editable,
        can_stop: !editable,
        can_edit_notes: editable,
        status: String::new(),
    };
    prefs.observe(&capture(true));
    assert!(
        prefs
            .update(Message::Microphone(Some("Twin".into())), root)
            .is_err()
    );
    assert!(
        matches!(prefs.update(Message::Microphone(Some("USB".into())), root).unwrap(),
        Effect::Request(Request::Microphone(id)) if id == "device:USB")
    );
    prefs.observe(&capture(false)); // The service is opening the microphone; active is still false.
    assert!(prefs.update(Message::Microphone(None), root).is_err());
    assert!(prefs.update(Message::PickNotebook, root).is_err());
}

#[test]
fn note_format_round_trips_literal_backslashes_and_line_breaks() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.observe(&Update::Capture {
        mode: "Notes".into(),
        active: false,
        can_start: true,
        ready_to_capture: true,
        can_stop: false,
        can_edit_notes: true,
        status: String::new(),
    });
    let notes = NotesPreferences {
        destination: Destination::Notebook("notes.md".into()),
        prefix: String::from("{date}\n"),
        separator: String::from("\\n\r\n"),
    };
    prefs.observe(&Update::NotesSettings(Some(notes.clone())));
    prefs
        .update(Message::Prefix(String::from("{time}\\n")), root)
        .unwrap();
    prefs.observe(&Update::NotesSettings(Some(notes)));
    assert!(
        matches!(prefs.update(Message::SaveFormat, root).unwrap(), Effect::Request(Request::NoteFormat(p, s)) if p == "{time}\n" && s == "\\n\r\n")
    );
}

#[test]
fn hourly_reminders_are_durable_and_emit_the_matching_service_request() {
    let dir = tempdir().unwrap();
    let mut prefs = Preferences::load(dir.path()).unwrap();
    assert!(prefs.hourly_reminders());
    assert!(matches!(
        prefs
            .update(Message::HourlyReminders(false), dir.path())
            .unwrap(),
        Effect::Request(Request::HourlyReminders(false))
    ));
    assert!(!Preferences::load(dir.path()).unwrap().hourly_reminders());
}

#[test]
fn legacy_hotkeys_keep_existing_commands_and_persist_new_default() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let path = root.join(storage::FILE);
    fs::write(&path, r#"{"bindings":["Alt+Shift+F9","Ctrl+Space","Alt+Shift+V"]}"#).unwrap();
    let settings = UiSettings::read(root).unwrap().unwrap();
    settings.save(root, Some(settings)).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        saved["bindings"],
        serde_json::json!(["Alt+Shift+F9", "Ctrl+Space", "Alt+Shift+V", "Alt+Shift+K"]),
    );
    assert_eq!(UiSettings::read(root).unwrap(), Some(settings));
}

#[test]
fn legacy_hotkey_collision_keeps_the_existing_owner() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let path = root.join(storage::FILE);
    fs::write(&path, r#"{"bindings":["Ctrl+Space","Alt+Shift+K","Alt+Shift+V"]}"#).unwrap();
    let settings = UiSettings::read(root).unwrap().unwrap();
    settings.save(root, Some(settings)).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        saved["bindings"],
        serde_json::json!(["Ctrl+Space", "Alt+Shift+K", "Alt+Shift+V", null]),
    );
    assert_eq!(UiSettings::read(root).unwrap(), Some(settings));

    let mut prefs = Preferences::load(root).unwrap();
    prefs.set_rebinding_available(true);
    let command = Shortcut::KeyboardControl;
    prefs.update(Message::EditHotkey(command), root).unwrap();
    let chosen: Chord = "Alt+Shift+F7".parse().unwrap();
    prefs.update(Message::CapturedChord(chosen), root).unwrap();
    let Effect::Rebind(command, chord) = prefs.update(Message::SaveHotkey, root).unwrap() else {
        panic!("expected the Keyboard control rebind");
    };
    prefs.commit_rebind(command, chord, root, |_, _| Ok(())).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(root.join(storage::FILE)).unwrap()).unwrap();
    assert_eq!(
        saved["bindings"],
        serde_json::json!(["Ctrl+Space", "Alt+Shift+K", "Alt+Shift+V", "Alt+Shift+F7"]),
    );
}

#[test]
fn hotkey_failure_preserves_draft_and_does_not_publish_an_unregistered_chord() {
    use iced::keyboard::{Key, Modifiers};
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut prefs = Preferences::load(root).unwrap();
    prefs.set_rebinding_available(true);
    prefs
        .update(Message::EditHotkey(Shortcut::Notes), root)
        .unwrap();
    prefs
        .update(
            Message::HotkeyPressed(Key::Character("k".into()), Modifiers::CTRL),
            root,
        )
        .unwrap();
    let Effect::Rebind(shortcut, chord) = prefs.update(Message::SaveHotkey, root).unwrap() else {
        panic!("expected rebind")
    };
    assert_eq!(chord.to_string(), "Ctrl+K");
    assert!(
        prefs
            .commit_rebind(shortcut, chord, root, |_, _| Err(io::Error::other(
                "reserved"
            )))
            .is_err()
    );
    assert_eq!(prefs.bindings().get(shortcut).unwrap().to_string(), "Alt+Shift+F9");
    assert!(matches!(
        prefs.update(Message::SaveHotkey, root).unwrap(),
        Effect::Rebind(_, _)
    ));
    prefs
        .commit_rebind(shortcut, chord, root, |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        Preferences::load(root).unwrap().bindings().get(shortcut),
        Some(chord)
    );
}

#[test]
fn failed_persistence_restores_the_previously_registered_chord() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut prefs = Preferences::load(root).unwrap();
    prefs.set_rebinding_available(true);
    let replacement: Chord = "Ctrl+F4".parse().unwrap();
    prefs
        .update(Message::EditHotkey(Shortcut::Recents), root)
        .unwrap();
    prefs
        .update(Message::CapturedChord(replacement), root)
        .unwrap();
    let mut attempts = Vec::new();
    let result = prefs.commit_rebind(Shortcut::Recents, replacement, root, |_, chord| {
        attempts.push(chord.unwrap().to_string());
        if attempts.len() == 1 {
            // Simulate a conflicting change after successful OS registration, but before publication.
            fs::write(root.join(storage::FILE), b"future settings")?;
        }
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(attempts, ["Ctrl+F4", "Alt+Shift+V"]);
    assert_eq!(
        fs::read(root.join(storage::FILE)).unwrap(),
        b"future settings"
    );
}

#[test]
fn hotkey_conflict_names_its_owner_and_escape_keeps_the_original() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.set_rebinding_available(true);
    prefs
        .update(Message::EditHotkey(Shortcut::Notes), root)
        .unwrap();
    let err = prefs
        .update(Message::CapturedChord("Ctrl+Space".parse().unwrap()), root)
        .err()
        .unwrap();
    assert!(err.to_string().contains("Record or stop"));
    assert!(prefs.cancel_hotkey());
    assert!(!prefs.recording_hotkey());
    assert_eq!(
        prefs.bindings().get(Shortcut::Notes).unwrap().to_string(),
        "Alt+Shift+F9"
    );
}

#[test]
fn model_cards_report_ready_enabled_and_selected_quant_transitions() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    let mut options = options(true, &[]);
    if let Update::Options { model, .. } = &mut options {
        *model = Some(PathBuf::from("models/fixture-q4_k.gguf"));
    }
    prefs.observe(&options);
    let entry = |id: &str, quant: &str| CatalogEntry {
        id: id.into(),
        label: format!("Fixture {quant}"),
        family: "fixture".into(),
        family_name: "Fixture".into(),
        quant: quant.into(),
        remote_name: format!("fixture-{quant}.gguf"),
        bytes: Some(100),
        sha256: Some("0".repeat(64)),
        source: format!("https://huggingface.co/fixture/repo/resolve/0123456/fixture-{quant}.gguf"),
        license: Some("test".into()),
        ram_mib: Some(1),
        ram_measured: false,
        guidance: None,
        kind: Some(local_asr::ModelKind::Speech),
        user_added: false,
        repo_id: Some("fixture/repo".into()),
        revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
        expected_path: PathBuf::from(format!("models/fixture-{quant}.gguf")),
        architecture: None,
        preferred: false,
    };
    prefs.set_model_catalog(vec![entry("fixture-q4", "q4_k"), entry("fixture-q6", "q6_k")]);
    prefs.set_ready_models(["fixture-q6".to_owned()]);
    let cards = prefs.model_cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].selected, "fixture-q4");
    assert_eq!(cards[0].enabled.as_deref(), Some("fixture-q4"));
    assert_eq!(cards[0].variants[0].label(true), "q4_k (enabled)");
    assert_eq!(cards[0].variants[1].label(false), "q6_k (ready)");

    prefs
        .update(
            Message::ChooseQuant { family: "fixture".into(), id: "fixture-q6".into() },
            root,
        )
        .unwrap();
    let cards = prefs.model_cards();
    assert_eq!(cards[0].selected, "fixture-q6");
    assert!(cards[0].variants.iter().any(|variant| variant.quant == "q6_k" && variant.ready));
    assert!(cards[0].variants.iter().any(|variant| variant.quant == "q4_k" && !variant.ready));
}

#[test]
fn only_explicit_catalog_actions_request_a_transfer_and_speaker_selection_is_separate() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.set_model_catalog(vec![CatalogEntry {
        id: "speaker-q8".into(),
        label: "Test speaker model".into(),
        family: "speaker".into(),
        family_name: "Test speaker model".into(),
        quant: "q8_0".into(),
        remote_name: "speaker.gguf".into(),
        bytes: Some(100),
        sha256: Some("0".repeat(64)),
        source: "https://huggingface.co/test/catalog/resolve/0123456/speaker.gguf".into(),
        license: Some("test".into()),
        ram_mib: Some(1),
        ram_measured: false,
        guidance: None,
        kind: Some(local_asr::ModelKind::Speaker),
        user_added: false,
        repo_id: Some("test/catalog".into()),
        revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
        expected_path: PathBuf::from("speaker.gguf"),
        architecture: None,
        preferred: false,
    }]);
    assert!(matches!(
        prefs
            .update(Message::Navigate(Section::Models), root)
            .unwrap(),
        Effect::FocusSection
    ));
    assert!(matches!(
        prefs.update(Message::PickSpeakerModel, root).unwrap(),
        Effect::PickSpeakerModel
    ));
    assert!(
        prefs
            .update(Message::ActivateCatalogModel("removed-id".into()), root)
            .is_err()
    );
    assert!(
        matches!(prefs.update(Message::ActivateCatalogModel("speaker-q8".into()), root).unwrap(),
            Effect::ActivateCatalogModel(id) if id == "speaker-q8"),
    );
    let confirm = || Message::ConfirmModelDownload("speaker-q8".into());
    assert!(matches!(prefs.update(confirm(), root).unwrap(), Effect::None));
    prefs.offer_model_download("speaker-q8".into());
    assert!(prefs.cancel_model_import());
    assert!(matches!(prefs.update(confirm(), root).unwrap(), Effect::None));
    prefs.offer_model_download("speaker-q8".into());
    assert!(matches!(prefs.update(Message::ConfirmModelDownload("another-id".into()), root).unwrap(), Effect::None));
    assert!(
        matches!(prefs.update(confirm(), root).unwrap(),
            Effect::DownloadModel(id) if id == "speaker-q8"),
    );
    assert!(matches!(prefs.update(confirm(), root).unwrap(), Effect::None));
    assert!(prefs.speaker.is_none() && prefs.model.is_none());
}

#[test]
fn model_setup_blocks_new_choices_until_the_controller_replies() {
    let root = Path::new(".");
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.record_transfer(TransferStage::Preparing);
    for action in [Message::PickModel, Message::PickEngine, Message::UseBundledEngine] {
        assert!(matches!(prefs.update(action, root).unwrap(), Effect::None));
    }
    prefs.record_transfer(TransferStage::CheckingCompatibility);
    prefs.observe(&Update::SpeechModelSelectionFinished { applied: false });
    prefs.record_model_progress(crate::models::Progress::Verifying); // A queued local status must not relock the controls or hide the result.
    assert_eq!(prefs.model_stage, Some(TransferStage::Failed));
    assert!(matches!(prefs.update(Message::PickModel, root).unwrap(), Effect::PickModel));
    assert!(matches!(prefs.update(Message::PickEngine, root).unwrap(), Effect::PickEngine));
}

#[test]
fn updates_section_is_before_about_advanced_stays_last_and_preferences_default_true() {
    let labels: Vec<_> = crate::preferences::view::SECTIONS.iter().map(|(_, label)| *label).collect();
    assert_eq!(&labels[labels.len()-3..], ["Updates", "About", "Advanced"]);
    assert_eq!(&labels[labels.len()-4..labels.len()-3], ["Storage & privacy"]);
    let prefs = Preferences::default();
    assert!(prefs.automatic_update_checks() && prefs.native_update_notifications());
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("ui-preferences.json"), r#"{"appearance":"system","hud_percent":100}"#).unwrap();
    let prefs = Preferences::load(root.path()).unwrap();
    assert!(prefs.automatic_update_checks() && prefs.native_update_notifications());
    let mut prefs = Preferences::load(root.path()).unwrap();
    let action = crate::update_center::UpdateUserAction::SetAutomaticChecks(false);
    assert!(matches!(
        prefs
            .update(Message::Update(action.clone()), root.path())
            .unwrap(),
        Effect::Update(crate::update_center::UpdateUserAction::SetAutomaticChecks(false))
    ));
    let reloaded = Preferences::load(root.path()).unwrap();
    assert!(!reloaded.automatic_update_checks() && reloaded.native_update_notifications());
    let mut prefs = reloaded;
    prefs
        .update(
            Message::Update(crate::update_center::UpdateUserAction::SetNativeNotifications(false)),
            root.path(),
        )
        .unwrap();
    let reloaded = Preferences::load(root.path()).unwrap();
    assert!(!reloaded.automatic_update_checks() && !reloaded.native_update_notifications());
    let before = (reloaded.automatic_update_checks(), reloaded.native_update_notifications());
    let mut prefs = reloaded;
    let check = crate::update_center::UpdateUserAction::CheckNow;
    assert!(matches!(
        prefs.update(Message::Update(check.clone()), root.path()).unwrap(),
        Effect::Update(crate::update_center::UpdateUserAction::CheckNow)
    ));
    assert_eq!((prefs.automatic_update_checks(), prefs.native_update_notifications()), before);
    prefs.show(Section::Updates);
    prefs.set_update_notice(Some("Could not reach GitHub Releases to check for updates.".into()));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(words.iter().any(|word| word == "Could not reach GitHub Releases to check for updates."));
    prefs.set_update_notice(None);
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(!words.iter().any(|word| word == "Could not reach GitHub Releases to check for updates."));
    prefs.ui_draft = Some(super::storage::UiSettings::default());
    assert!(prefs
        .update(
            Message::Update(crate::update_center::UpdateUserAction::SetAutomaticChecks(true)),
            root.path(),
        )
        .is_err());
    assert_eq!((prefs.automatic_update_checks(), prefs.native_update_notifications()), before);
}

#[test]
fn settings_lists_about_in_its_navigation() {
    let prefs = Preferences::default();
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(words.iter().any(|label| label == "About"));
}

#[test]
fn settings_about_shows_desktop_product_version() {
    let mut prefs = Preferences::default();
    prefs.show(Section::About);
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    let versions: Vec<_> = words.iter().filter_map(|word| word.strip_prefix("Version ")).collect();
    assert_eq!(versions, [utterlane_desktop::PRODUCT_VERSION]);
}

/// Advanced is a catch-all destination, so it stays below the named sections even when new
/// screens are added. About is not a terminal marker for that ordering.
#[test]
fn advanced_is_the_last_settings_section() {
    let labels: Vec<&str> = super::view::SECTIONS.iter().map(|(_, label)| *label).collect();
    assert_eq!(labels.last(), Some(&"Advanced"));
    assert_eq!(labels.iter().filter(|label| **label == "Advanced").count(), 1);
}

#[test]
fn storage_settings_explain_external_originals_instead_of_offering_copy_limits() {
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.observe(&Update::RetentionPolicy(
        utterlane_desktop::settings::Settings::default().retention_policy(),
    ));
    prefs.show(Section::Storage);
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(words.iter().any(|s| s.contains("Storage & privacy")));
    assert!(!words.iter().any(|s| s.contains("Imported audio limits")));
    assert!(words.iter().any(|s| s.contains("live recordings")));
}

#[test]
fn retention_form_waits_for_confirmed_consent_and_autosaves_each_edit() {
    use utterlane_desktop::retention::{RetentionPolicy, RetentionWindow::*};
    let dir = tempdir().unwrap();
    let source = dir.path().join("original.wav");
    fs::write(&source, b"fixture original").unwrap();
    let mut prefs = Preferences::default();
    let initial = RetentionPolicy {
        text: Some(OneDay),
        audio: None,
        audio_format: Default::default(),
        import_max_seconds: None,
        import_max_mb: None,
    };
    let edit = |change| Message::Retention(change);
    prefs.observe(&options(false, &[]));
    prefs.observe(&Update::RetentionPolicy(initial));
    assert!(prefs.retention.confirmed.is_none());
    prefs.observe(&options(true, &[]));
    assert!(
        prefs
            .update(edit(RetentionMessage::Audio(true)), dir.path())
            .is_err()
    );
    prefs.observe(&Update::RetentionPolicy(initial));
    let effect = prefs
        .update(edit(RetentionMessage::Audio(true)), dir.path())
        .unwrap();
    let Effect::Request(Request::RetentionPolicy {
        policy: first,
        revision: first_revision,
    }) = effect
    else {
        panic!("expected first retention autosave request")
    };
    assert_eq!(
        first,
        RetentionPolicy {
            audio: Some(OneHour),
            ..initial
        }
    );
    prefs.observe(&Update::RetentionPolicy(first));
    prefs.observe(&Update::RetentionPolicySaved {
        revision: first_revision,
        result: Ok(first),
    });
    assert!(!prefs.retention.dirty);
    let effect = prefs
        .update(edit(RetentionMessage::AudioWindow(SixHours)), dir.path())
        .unwrap();
    let Effect::Request(Request::RetentionPolicy {
        policy: second,
        revision: second_revision,
    }) = effect
    else {
        panic!("expected second retention autosave request")
    };
    assert_ne!(second_revision, first_revision);
    assert_eq!(
        second,
        RetentionPolicy {
            audio: Some(SixHours),
            ..first
        }
    );
    prefs.show(Section::Storage);
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        !words
            .iter()
            .any(|word| word == "Save retention settings" || word == "Revert to saved"),
        "retention controls must not require an explicit save: {words:?}"
    );
    assert!(
        words.iter().any(|word| word.contains("Changes save automatically")),
        "{words:?}"
    );
    prefs.observe(&Update::Notice("Storage unavailable".into()));
    assert_eq!(prefs.retention.confirmed, Some(first));
    assert_eq!(prefs.retention.audio_window, SixHours);
    assert_eq!(fs::read(source).unwrap(), b"fixture original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn progress_bar_style_defaults_to_barber_pole_and_loads_from_legacy_ui_preferences() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    assert_eq!(ProgressBarStyle::default(), ProgressBarStyle::BarberPole);
    assert_eq!(ProgressBarStyle::BarberPole.to_string(), "Barber pole");
    assert_eq!(ProgressBarStyle::Simplified.to_string(), "Simplified");
    assert_eq!(
        Preferences::load(root).unwrap().progress_bar_style(),
        ProgressBarStyle::BarberPole
    );
    fs::write(
        root.join(storage::FILE),
        br#"{"appearance":"dark","hud_percent":120}"#,
    )
    .unwrap();
    let legacy = Preferences::load(root).unwrap();
    assert_eq!(legacy.appearance(), Some(true));
    assert_eq!(legacy.hud_scale(), 1.2);
    assert_eq!(legacy.progress_bar_style(), ProgressBarStyle::BarberPole);
}

#[test]
fn progress_bar_style_persists_immediately_without_touching_other_preferences() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let service = root.join("settings.json");
    fs::write(&service, b"service owns this file").unwrap();
    let mut prefs = Preferences::load(root).unwrap();
    prefs.update(Message::Theme(ThemeChoice::Dark), root).unwrap();
    prefs.update(Message::HudScale(175), root).unwrap();
    prefs.update(Message::CollapseHud(false), root).unwrap();
    assert!(matches!(
        prefs
            .update(
                Message::ProgressBarStyle(ProgressBarStyle::Simplified),
                root
            )
            .unwrap(),
        Effect::None
    ));
    let reopened = Preferences::load(root).unwrap();
    assert_eq!(reopened.progress_bar_style(), ProgressBarStyle::Simplified);
    assert_eq!(reopened.appearance(), Some(true));
    assert_eq!(reopened.hud_scale(), 1.75);
    assert!(!reopened.collapse_hud());
    assert_eq!(fs::read(&service).unwrap(), b"service owns this file");
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(storage::FILE)).unwrap()).unwrap();
    assert_eq!(saved["progress_bar_style"], "simplified");

    prefs.update(Message::Theme(ThemeChoice::Light), root).unwrap();
    let reopened = Preferences::load(root).unwrap();
    assert_eq!(reopened.appearance(), Some(false));
    assert_eq!(reopened.progress_bar_style(), ProgressBarStyle::Simplified);

    let mut stale = Preferences::load(root).unwrap();
    let mut current = Preferences::load(root).unwrap();
    current
        .update(
            Message::ProgressBarStyle(ProgressBarStyle::BarberPole),
            root,
        )
        .unwrap();
    assert!(stale.update(Message::Theme(ThemeChoice::Dark), root).is_err());
    assert_eq!(
        Preferences::load(root).unwrap().progress_bar_style(),
        ProgressBarStyle::BarberPole
    );
}

#[test]
fn appearance_section_owns_theme_and_progress_bar_style_selectors() {
    let labels: Vec<&str> = super::view::SECTIONS.iter().map(|(_, label)| *label).collect();
    assert_eq!(labels.first(), Some(&"General"));
    assert_eq!(labels.iter().filter(|label| **label == "Appearance").count(), 1);
    assert_eq!(labels.last(), Some(&"Advanced"));

    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.show(Section::General);
    let general = crate::surfaces::surface_words(
        prefs.view().map(crate::app::Message::Preferences),
    );
    assert!(
        general
            .iter()
            .all(|word| word != "Theme" && word != "Barber pole" && word != "Simplified"),
        "the theme selector moved out of General: {general:?}"
    );
    assert!(general.iter().any(|word| word == "Startup"), "{general:?}");
    assert!(general.iter().any(|word| word == "Live transcription"), "{general:?}");

    prefs.show(Section::Appearance);
    let appearance = crate::surfaces::surface_words(
        prefs.view().map(crate::app::Message::Preferences),
    );
    for expected in [
        "Appearance",
        "Theme",
        "Progress bars",
        "Progress bar style",
    ] {
        assert!(
            appearance.iter().any(|word| word == expected),
            "missing {expected}: {appearance:?}"
        );
    }
    assert!(
        appearance.iter().any(|word| word.contains("System follows your device")),
        "{appearance:?}"
    );
    assert!(
        appearance.iter().any(|word| word.contains("Simplified uses one plain solid fill")),
        "{appearance:?}"
    );
    assert!(
        appearance.iter().any(|word| word.contains("Barber pole uses animated stripes")),
        "{appearance:?}"
    );

    let dir = tempdir().unwrap();
    prefs.update(Message::Theme(ThemeChoice::Dark), dir.path()).unwrap();
    assert_eq!(Preferences::load(dir.path()).unwrap().appearance(), Some(true));
    assert_eq!(prefs.progress_bar_style(), ProgressBarStyle::BarberPole);
}

#[test]
fn settings_and_onboarding_render_model_transfer_progress_with_the_shared_bar() {
    let dir = tempdir().unwrap();
    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    prefs.set_model_catalog(crate::models::catalog(dir.path()).unwrap());
    assert!(!prefs.model_cards().is_empty(), "fixture needs a model card");
    prefs.record_transfer(TransferStage::Preparing);
    assert_eq!(prefs.transfer_progress(), None);
    prefs.record_model_progress(crate::models::Progress::Transferring { bytes: 4, total: 4 });
    assert_eq!(prefs.transfer_progress(), Some((4, 4)));

    prefs.show(Section::Models);
    let settings = crate::surfaces::surface_words(
        prefs.view().map(crate::app::Message::Preferences),
    );
    assert!(
        settings
            .iter()
            .any(|word| word.starts_with("Transferring model · ")),
        "{settings:?}"
    );

    let mut screenshots = Vec::new();
    for style in ProgressBarStyle::ALL {
        let _ = prefs.update(Message::ProgressBarStyle(style), dir.path()).unwrap();
        assert_eq!(prefs.progress_bar_style(), style);
        let (words, pixels) = render_onboarding_guide(&prefs);
        assert!(
            words.iter().any(|word| word == "Moondream Parakeet Ultra"),
            "{words:?}"
        );
        screenshots.push(pixels);
    }
    let differing = differing_pixels(&screenshots[0], &screenshots[1]);
    assert!(
        differing >= 20,
        "the onboarding transfer bar must visibly change between styles, got {differing} differing pixels"
    );
    prefs.record_model_progress(crate::models::Progress::Verifying);
    assert_eq!(prefs.transfer_progress(), None);
}

#[test]
fn failed_progress_style_save_keeps_applied_style_on_previous_saved_value() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut prefs = Preferences::load(root).unwrap();
    prefs.update(Message::Theme(ThemeChoice::Dark), root).unwrap();
    let mut saved_barber = Preferences::load(root).unwrap();
    let mut stale = Preferences::load(root).unwrap();
    prefs
        .update(Message::ProgressBarStyle(ProgressBarStyle::Simplified), root)
        .unwrap();
    assert!(
        stale
            .update(Message::ProgressBarStyle(ProgressBarStyle::Simplified), root)
            .is_err(),
        "stale writer must fail instead of overwriting newer preferences"
    );
    assert_eq!(stale.progress_bar_style(), ProgressBarStyle::BarberPole);
    assert_eq!(stale.progress_bar_style_choice(), ProgressBarStyle::Simplified);
    assert_eq!(
        stale.ui_draft.as_ref().map(|draft| draft.progress_bar_style),
        Some(ProgressBarStyle::Simplified)
    );
    assert_eq!(
        Preferences::load(root).unwrap().progress_bar_style(),
        ProgressBarStyle::Simplified,
        "failed draft must not overwrite the newer saved file"
    );
    for preferences in [&mut stale, &mut saved_barber] {
        prepare_onboarding_transfer(preferences, root);
    }
    let mut saved_simplified = Preferences::load(root).unwrap();
    prepare_onboarding_transfer(&mut saved_simplified, root);
    let (_, rendered_saved_barber) = render_onboarding_guide(&saved_barber);
    let (_, rendered_saved_simplified) = render_onboarding_guide(&saved_simplified);
    let (_, rendered_stale) = render_onboarding_guide(&stale);
    assert!(
        differing_pixels(&rendered_saved_barber, &rendered_saved_simplified) >= 20,
        "the rendering fixture must distinguish the two saved styles"
    );
    assert_eq!(
        rendered_stale, rendered_saved_barber,
        "the failed draft must render the previous saved Barber pole style"
    );
    stale.show(Section::Appearance);
    let words = crate::surfaces::surface_words(stale.view().map(crate::app::Message::Preferences));
    assert!(words.iter().any(|word| word == "Unsaved local preference"), "{words:?}");
    assert!(
        words
            .iter()
            .any(|word| word.contains("The previous settings are in use.")),
        "{words:?}"
    );
    assert!(
        words
            .iter()
            .any(|word| word == crate::progress::style_hint(ProgressBarStyle::BarberPole)),
        "hint must describe the applied saved style: {words:?}"
    );
    assert!(
        !words
            .iter()
            .any(|word| word == crate::progress::style_hint(ProgressBarStyle::Simplified)),
        "draft style must not be described as applied: {words:?}"
    );
}

#[test]
fn unavailable_codec_shows_effective_wav_and_disables_compression_toggle() {
    use utterlane_desktop::retention::{AudioFormat, RetentionPolicy, RetentionWindow::*};
    use utterlane_desktop::settings::Settings;

    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    let policy = Settings::default().retention_policy();
    assert_eq!(policy.audio_format, AudioFormat::M4aAacLc);
    let stored = RetentionPolicy {
        text: Some(SevenDays),
        audio: Some(OneDay),
        ..policy
    };
    prefs.observe(&Update::RetentionPolicy(stored));
    prefs.observe(&Update::ArchiveCapability(false));
    prefs.show(Section::Storage);
    assert!(!prefs.retention.effective_compress());
    assert!(!prefs.retention.compression_editable(true));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 7 days · Audio: 1 day · WAV")),
        "{words:?}"
    );
    assert!(
        !words.iter().any(|word| word.starts_with("Saved policy") && word.contains("M4A")),
        "{words:?}"
    );
    assert!(
        words
            .iter()
            .any(|word| word.contains("M4A unavailable in this installation") && word.contains("New recordings use WAV")),
        "{words:?}"
    );
    // Saving another retention edit keeps the stored M4A preference for when the codec returns.
    let Effect::Request(Request::RetentionPolicy {
        policy: submitted,
        revision,
    }) = prefs
        .update(
            Message::Retention(RetentionMessage::TextWindow(SixHours)),
            Path::new("."),
        )
        .unwrap()
    else {
        panic!("expected retention autosave request")
    };
    assert_eq!(submitted.text, Some(SixHours));
    assert_eq!(submitted.audio_format, AudioFormat::M4aAacLc);
    prefs.observe(&Update::RetentionPolicy(submitted));
    prefs.observe(&Update::RetentionPolicySaved {
        revision,
        result: Ok(submitted),
    });
    assert!(!prefs.retention.dirty);

    prefs.observe(&Update::ArchiveCapability(true));
    assert!(prefs.retention.effective_compress());
    assert!(prefs.retention.compression_editable(true));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 6 hours · Audio: 1 day · M4A")),
        "{words:?}"
    );

    // An explicit WAV choice remains WAV and is not shown as enabled compression.
    let explicit_wav = RetentionPolicy {
        audio_format: AudioFormat::Wav,
        ..stored
    };
    prefs.observe(&Update::RetentionPolicy(explicit_wav));
    assert!(!prefs.retention.compress);
    assert!(!prefs.retention.effective_compress());
    assert!(prefs.retention.compression_editable(true));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 7 days · Audio: 1 day · WAV")),
        "{words:?}"
    );
}


#[test]
fn explicit_wav_choice_stays_wav_when_codec_is_unavailable() {
    use utterlane_desktop::retention::{AudioFormat, RetentionPolicy, RetentionWindow::*};
    use utterlane_desktop::settings::Settings;

    let mut prefs = Preferences::default();
    prefs.observe(&options(true, &[]));
    let stored_wav = RetentionPolicy {
        audio_format: AudioFormat::Wav,
        text: Some(SevenDays),
        audio: Some(OneDay),
        ..Settings::default().retention_policy()
    };
    prefs.observe(&Update::RetentionPolicy(stored_wav));
    prefs.observe(&Update::ArchiveCapability(false));
    prefs.show(Section::Storage);
    assert!(!prefs.retention.compress);
    assert!(!prefs.retention.effective_compress());
    assert!(!prefs.retention.compression_editable(true));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 7 days · Audio: 1 day · WAV")),
        "{words:?}"
    );
    assert!(
        words.iter().any(|word| word.contains("M4A unavailable in this installation") && word.contains("New recordings use WAV")),
        "{words:?}"
    );
    assert!(
        !words.iter().any(|word| word.contains("stored compression choice is kept")),
        "an explicit WAV choice must not be described as stored M4A compression: {words:?}"
    );
    let Effect::Request(Request::RetentionPolicy {
        policy: submitted,
        revision,
    }) = prefs
        .update(
            Message::Retention(RetentionMessage::TextWindow(SixHours)),
            Path::new("."),
        )
        .unwrap()
    else {
        panic!("expected retention autosave request")
    };
    assert_eq!(submitted.text, Some(SixHours));
    assert_eq!(submitted.audio_format, AudioFormat::Wav);
    prefs.observe(&Update::RetentionPolicy(submitted));
    prefs.observe(&Update::RetentionPolicySaved {
        revision,
        result: Ok(submitted),
    });
    assert!(!prefs.retention.dirty);
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 6 hours · Audio: 1 day · WAV")),
        "{words:?}"
    );

    prefs.observe(&Update::ArchiveCapability(true));
    assert!(!prefs.retention.effective_compress());
    assert!(prefs.retention.compression_editable(true));
    let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
    assert!(
        words.iter().any(|word| word.starts_with("Saved policy · Text: 6 hours · Audio: 1 day · WAV")),
        "explicit WAV stays effective after the codec becomes available: {words:?}"
    );
}
