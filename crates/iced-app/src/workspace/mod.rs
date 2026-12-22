//! Native Blue Harmony workspace. Views emit intentions; the host owns capture, delivery, storage and window lifetimes.

mod artwork;
mod chrome;
mod controls;
mod focus;
mod guide;
mod home;
mod multiline;
pub(crate) const HOME_RECORD_ID: &str = "home-record";
pub(crate) const QUIT_BUTTON_ID: &str = "workspace-quit";
pub(crate) const SETTINGS_BUTTON_ID: &str = "workspace-settings";
pub(crate) const HOME_ROUTES_ID: &str = "home-recording-routes";
pub(crate) const IMPORT_FILES_ID: &str = "import-files-invoker";
pub(crate) const IMPORT_FOLDER_ID: &str = "import-folder-invoker";
/// Stable names for messages that offer the right-click copy menu.
pub(crate) const NOTICE_ID: &str = "workspace-notice";
pub(crate) const DISCARD_WARNING_ID: &str = "workspace-discard-warning";
pub(crate) const FOCUS_SCOPE: &str = "workspace-focus";
pub(crate) const CONTENT_SCOPE: &str = "workspace-content";
pub(crate) const DRAWER_SCOPE: &str = "workspace-drawer";
pub(crate) const RAIL_BUTTON_ID: &str = "workspace-rail";
pub(crate) const SKIP_BUTTON_ID: &str = "workspace-skip";
pub(crate) const DOCUMENT_SCROLL_ID: &str = "workspace-document";
pub(crate) use guide::GUIDE_HEADING_ID;
mod statistics;
mod style;
mod switch;
mod transcript;
pub(crate) use transcript::LIVE_SCROLL;

pub use chrome::shell;
pub(crate) use controls::{
    action_button, covered, focusable_tooltip, keyboard_choice, keyboard_pick_list,
    keyboard_toggle, message_menu_panel, named_action_button, named_keyboard_choice,
    named_keyboard_pick_list, named_keyboard_radio, standard_button, standard_button_widget,
};
pub(crate) use crate::message_menu::message_area;
pub(crate) use focus::{cycle_focus, focus_first_in, focus_in, focus_target_exists, reveal_focus};
#[cfg(test)]
pub(crate) use focus::{cycle_operation, reveal_operation};
pub use guide::Guide;
pub use style::theme;
pub(crate) use style::{BUTTON_PADDING, Look, replay_violet};
pub(crate) use switch::animated_switch;

use iced::Element;
use style::Colors;
use utterlane_controller::service::WritingStatistics;

pub(crate) fn result_transcript(value: &str) -> Element<'_, Action> {
    multiline::read_only(value, 200.)
}

pub(crate) fn original_path(value: &str) -> Element<'_, Action> {
    multiline::read_only(value, 56.)
}

pub(crate) fn recovery_transcript<'a, M: 'a>(value: &'a str) -> Element<'a, M> {
    multiline::read_only_in(value, "recovery-transcript-viewport", 92.)
}

pub(crate) fn diagnostic_log<'a, M: 'a>(
    content: &'a iced::widget::text_editor::Content,
    on_action: fn(iced::widget::text_editor::Action) -> M,
    on_copy: fn() -> M,
) -> Element<'a, M> {
    multiline::controlled(content, 280., on_action, on_copy)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Home,
    History,
    Imports,
    Statistics,
    Guide,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::History => "History",
            Self::Imports => "Imports",
            Self::Statistics => "Statistics",
            Self::Guide => "Getting started",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Home => "Your recording workspace.",
            Self::History => "Find a transcript and pick up where you left off.",
            Self::Imports => "Transcribe files and folders while you keep recording.",
            Self::Statistics => "Review usage in this local workspace.",
            Self::Guide => "Set up the parts of Utterlane you want to use.",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Navigate(Page),
    ToggleRail,
    SkipWorkspace,
    Settings,
    Hud,
    Tray,
    Quit,
    Start,
    Stop,
    Mode(String),
    HomeSpeakerLabels(bool),
    /// A retained result's stable ID, never the displayed title or a list index.
    Open(String),
    ImportFiles,
    GuideComplete,
    SettingsSection(&'static str, &'static str),
    HomeRoutes(String),
    RecordingPreference(crate::preferences::Message),
    CopyHome,
    /// Open the compact copy menu for one presented message.
    OpenMessageMenu(&'static str, Option<iced::Point>),
    HomeScroll(bool),
    ResizeHome(f32),
    GuideTo(usize),
    GuideBack,
    GuidePractice(guide::PracticeAction),
    StatisticsFilter(statistics::Filters),
    ReviewUpdate,
    DismissUpdateBanner(crate::update_center::UpdateComponent),
}

pub struct ViewState {
    pub page: Page,
    /// Available width of the main window in logical units, not physical screen pixels.
    pub width: f32,
    /// Manual toggle relative to the responsive default: opens the narrow rail/drawer or collapses the wide sidebar.
    pub expanded: bool,
    pub mode: String,
    pub active: bool,
    pub can_stop: bool,
    pub can_start: bool,
    pub ready_to_capture: bool,
    pub capture_status: String,
    pub discard_warning: Option<String>,
    /// Only a Home-originating take belongs in this field.
    pub home_text: String,
    pub home_height: f32,
    /// Set only when a Home transcript finishes. Other capture origins do not change this flag.
    pub home_finished: bool,
    /// Newest first: (stable result ID, title, short detail).
    pub history: Vec<(String, String, String)>,
    pub imports_remaining: usize,
    pub notice: String,
    /// False until the first successful catalog snapshot, so startup does not claim an empty History.
    pub history_loaded: bool,
    pub can_tray: bool,
    pub model_name: String,
    pub route_name: String,
    pub recognition_status: String,
    /// Set only for a registered shortcut; rebindings replace this hint immediately.
    pub shortcut: String,
    pub home_status: String,
    pub guide: Guide,
    /// `None` means the retained-results reader has not supplied a snapshot.
    pub statistics: Option<WritingStatistics>,
    pub statistics_filters: statistics::Filters,
    pub update_banners: crate::update_center::BannerDisplay,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            page: Page::Home,
            width: 1200.,
            expanded: false,
            mode: "Dictation".into(),
            active: false,
            can_stop: false,
            can_start: false,
            ready_to_capture: false,
            capture_status: String::new(),
            discard_warning: None,
            home_text: String::new(),
            home_height: transcript::LIVE_DEFAULT,
            home_finished: false,
            history: Vec::new(),
            imports_remaining: 0,
            notice: String::new(),
            history_loaded: false,
            can_tray: false,
            model_name: String::new(),
            route_name: String::new(),
            recognition_status: String::new(),
            shortcut: String::new(),
            home_status: String::new(),
            guide: Guide::default(),
            statistics: None,
            statistics_filters: Default::default(),
            update_banners: crate::update_center::BannerDisplay::default(),
        }
    }
}

impl ViewState {
    pub fn set_statistics(&mut self, stats: &WritingStatistics) {
        self.statistics = Some(stats.clone());
    }

    pub fn navigate(&mut self, page: Page) {
        if self.page == Page::Guide && page != Page::Guide {
            self.guide.leave_step();
        }
        self.page = page;
        if self.width <= 880. {
            self.expanded = false;
        }
    }

    /// Let Escape dismiss the narrow drawer before handling workspace-level commands.
    pub fn close_drawer(&mut self) -> bool {
        if self.width <= 880. && self.expanded {
            self.expanded = false;
            return true;
        }
        false
    }

    pub(crate) fn drawer_open(&self) -> bool {
        self.layout().drawer
    }

    fn record_enabled(&self) -> bool {
        self.can_stop || self.can_start
    }

    pub(crate) fn live_switch_block_reason(&self, target: &str) -> Option<&'static str> {
        hud_core::live_modes::switch_block_reason(&self.mode, target, self.can_stop)
    }

    pub fn can_copy_home(&self) -> bool {
        self.home_finished && !self.home_text.is_empty()
    }

    fn layout(&self) -> Layout {
        Layout::new(self.width, self.expanded)
    }
}

#[derive(Debug, Copy, Clone)]
struct Layout {
    sidebar: f32,
    drawer: bool,
    narrow: bool,
    mode_columns: usize,
    stack_dashboard: bool,
    inset: f32,
    panel_padding: f32,
}

impl Layout {
    fn new(width: f32, toggled: bool) -> Self {
        let narrow = width <= 640.;
        let compact = width <= 880.;
        let drawer = narrow && toggled;
        let stack_dashboard = narrow || (compact && toggled);
        let sidebar = match (narrow, compact, toggled) {
            (true, _, true) => 205.,
            (true, _, false) => 0.,
            (_, true, true) => 195.,
            (_, true, false) | (_, false, true) => 66.,
            _ if width <= 1100. => 190.,
            _ => 222.,
        };
        Self {
            sidebar,
            drawer,
            narrow,
            mode_columns: if stack_dashboard { 3 } else { 5 },
            stack_dashboard,
            inset: if narrow {
                14.
            } else if width <= 1100. {
                24.
            } else {
                (width * 0.034).clamp(18., 50.)
            },
            panel_padding: if width <= 1100. { 16. } else { 20. },
        }
    }
}

/// Body only. `shell` owns the page heading, navigation, global notice and vertical scrolling.
pub fn page(s: &ViewState, dark: bool) -> Element<'_, Action> {
    page_with_preferences(s, None, dark)
}

pub(crate) fn page_with_preferences<'a>(
    s: &'a ViewState,
    preferences: Option<&'a crate::preferences::Preferences>,
    dark: bool,
) -> Element<'a, Action> {
    let c = Colors::new(dark);
    let progress_style = preferences
        .map(crate::preferences::Preferences::progress_bar_style)
        .unwrap_or_default();
    match s.page {
        Page::Home => home::home(s, c, None, home::MeetingSpeakerControls::default()),
        Page::Statistics => statistics::page(s, c, progress_style),
        Page::Guide => guide::page(s, preferences, c),
        Page::History => home::recent(s, c, false),
        Page::Imports => controls::command(
            "Choose audio files…",
            artwork::Glyph::Upload,
            Some(Action::ImportFiles),
            c,
        ),
    }
}

pub(crate) fn home_page<'a>(
    state: &'a ViewState,
    preferences: &'a crate::preferences::Preferences,
    speaker_model_ready: bool,
    dark: bool,
) -> Element<'a, Action> {
    let (on, one_speaker) = preferences
        .meeting_speaker_choice()
        .unwrap_or((false, false));
    let meeting = home::MeetingSpeakerControls {
        on,
        one_speaker,
        model_ready: speaker_model_ready,
        writable: preferences.capture_preferences_writable(),
    };
    home::home(
        state,
        Colors::new(dark),
        Some(preferences.language_view().map(Action::RecordingPreference)),
        meeting,
    )
}

pub fn view<'a>(
    s: &'a ViewState,
    content: Option<Element<'a, Action>>,
    dark: bool,
) -> Element<'a, Action> {
    shell(
        s,
        content.unwrap_or_else(|| page(s, dark)),
        std::convert::identity,
        dark,
    )
}

#[cfg(test)]
mod tests;
