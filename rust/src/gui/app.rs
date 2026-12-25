//! The launcher's state and the window shell: sidebar (active campaign, search, page list),
//! launch bar and dialogs. `App` holds everything; after every event `refresh` pushes the
//! current state into the window, so the `.slint` files never hold state of their own. Each
//! page's data and handlers live in `gui::pages::*`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use super::gamepad::PadInput;
use slint::{CloseRequestResponse, ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, Weak};

use crate::backend::campaign_files::newest_save;
use crate::backend::campaigns::{CAMPAIGNS, Campaign, activate, active_campaign, by_id, save_last_campaign_id};
use crate::backend::launch::launcher_prefs;
use crate::backend::log;
use crate::backend::mod_catalog::{CatalogEntry, load_mod_catalog};
use crate::backend::paths::SharedPaths;
use crate::backend::readiness::{Readiness, readiness};
use crate::backend::rpu_install::delete_rpu;
use crate::backend::schema::{Catalog, Page, load_catalog};

use super::jobs::{JobOutcome, Jobs};
use super::models::{List, handle, list, sync};
use super::pages;
use super::pages::mods::ModsPage;
use super::pages::play::PlayPage;
use super::store::Store;
use super::{
    AppWindow, BundledItem, CampaignTile, FocusMover, FolderLink, InfoLine, ModItem, NavItem, SaveCard, SearchHit,
    SettingItem, SetupStep, Theme,
};

/// What happens when an "are you sure?" dialog is confirmed. One flat enum rather than a
/// callback per dialog (`docs/adr/0005-boring-rust.md`).
pub(crate) enum ConfirmAction {
    AddCampaignToSteam(&'static Campaign),
    UninstallRpu,
    UninstallCampaign(&'static Campaign),
    RepairCampaign(&'static Campaign),
    DeleteMod {
        dat: String,
        extra: Vec<String>,
        catalog_id: Option<String>,
        extract_to: Option<String>,
    },
    SwitchCampaign(&'static Campaign),
    DeleteSave(u32),
    /// Start the game although jobs are still running (they stop with the launcher).
    LaunchAnyway {
        to_main_menu: bool,
    },
    /// Close the window although jobs are still running.
    CloseAnyway,
}

pub(crate) enum DialogKind {
    Error,
    Info,
    Confirm(ConfirmAction),
}

/// The one dialog on screen, if any (ADR 0009: job outcomes and confirmations are modal).
pub(crate) struct Dialog {
    kind: DialogKind,
    title: String,
    message: String,
    confirm_label: String,
    cancel_label: String,
    danger: bool,
}

/// One sidebar entry. Settings pages are looked up by name rather than by index, so a reload
/// that changes the page set can't leave a stale index pointing at the wrong page.
pub(crate) enum NavEntry {
    Play,
    Mods,
    Rpu,
    /// The few settings most players touch, collected from the pages below.
    Essentials,
    Settings(String),
    Launcher,
}

impl NavEntry {
    pub(crate) fn key(&self) -> String {
        match self {
            NavEntry::Play => "play".to_string(),
            NavEntry::Mods => "mods".to_string(),
            NavEntry::Rpu => "rpu".to_string(),
            NavEntry::Essentials => "essentials".to_string(),
            NavEntry::Settings(name) => format!("settings:{name}"),
            NavEntry::Launcher => "launcher".to_string(),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            NavEntry::Play => "Play".to_string(),
            NavEntry::Mods => "Mods".to_string(),
            NavEntry::Rpu => "Restoration Project".to_string(),
            NavEntry::Essentials => "Essentials".to_string(),
            NavEntry::Settings(name) => name.clone(),
            NavEntry::Launcher => "Launcher".to_string(),
        }
    }
}

/// Schema pages that don't get a sidebar entry of their own: they're shown inside the RPU and
/// Launcher pages instead.
const NESTED_PAGES: [&str; 3] = ["Launcher", "Restoration Project", "Unofficial Patch"];

/// `campaign` gates the RPU entry: RPU is a CE-only content overlay (see `GLOSSARY.md`).
fn build_nav(catalog: &Catalog, campaign: &Campaign) -> Vec<NavEntry> {
    let mut nav = vec![NavEntry::Play, NavEntry::Mods];
    if campaign.id == "ce" {
        nav.push(NavEntry::Rpu);
    }
    nav.push(NavEntry::Essentials);
    for page in &catalog.pages {
        if !NESTED_PAGES.contains(&page.name.as_str()) {
            nav.push(NavEntry::Settings(page.name.clone()));
        }
    }
    nav.push(NavEntry::Launcher);
    nav
}

/// What the player chose to launch, handed back to `main` once the window has closed.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchRequest {
    pub mode: String,
    pub slot: Option<u32>,
}

/// Where `App` leaves its `LaunchRequest` for `main` to pick up after the event loop ends.
pub type LaunchSlot = Rc<RefCell<Option<LaunchRequest>>>;

/// The long-lived list models the window shows (see `gui::models`).
pub(crate) struct Models {
    pub nav: List<NavItem>,
    pub tiles: List<CampaignTile>,
    pub steps: List<SetupStep>,
    pub hits: List<SearchHit>,
    pub settings: List<SettingItem>,
    pub saves: List<SaveCard>,
    pub mods_installed: List<ModItem>,
    pub mods_available: List<ModItem>,
    pub bundled: List<BundledItem>,
    pub links: List<FolderLink>,
    pub about: List<InfoLine>,
}

impl Models {
    fn new() -> Self {
        Models {
            nav: list(),
            tiles: list(),
            steps: list(),
            hits: list(),
            settings: list(),
            saves: list(),
            mods_installed: list(),
            mods_available: list(),
            bundled: list(),
            links: list(),
            about: list(),
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "top-level UI state: each flag is an independent piece of the app's state"
)]
pub(crate) struct App {
    pub(crate) paths: SharedPaths,
    pub(crate) campaign: &'static Campaign,
    pub(crate) store: Store,
    pub(crate) mod_catalog: Vec<CatalogEntry>,
    pub(crate) nav: Vec<NavEntry>,
    current: usize,
    /// While this holds two letters or more, the search results replace the page.
    pub(crate) search: String,
    /// Settings pages list only what differs from the defaults.
    pub(crate) only_changed: bool,
    pub(crate) capturing_key: Option<String>,
    /// Inline validation errors for settings fields, by setting id (ADR 0009).
    pub(crate) setting_errors: HashMap<String, String>,
    pub(crate) jobs: Jobs,
    /// Live status text for in-flight jobs, keyed the same way as `campaigns_busy`/`mods.busy`
    /// (a campaign id, a mod id, "rpu") - see `docs/adr/0006-indeterminate-download-progress.md`.
    pub(crate) job_stages: HashMap<String, String>,
    pub(crate) play: PlayPage,
    pub(crate) mods: ModsPage,
    pub(crate) campaigns_busy: HashMap<&'static str, String>,
    pub(crate) campaigns_pending_update: HashMap<&'static str, String>,
    /// When each campaign was last saved in, for its tile. Read once per reload.
    pub(crate) last_saves: HashMap<&'static str, SystemTime>,
    pub(crate) fallout1_path_error: Option<String>,
    pub(crate) fallout1_autodetect_tried: bool,
    pub(crate) rpu_pending_update: Option<String>,
    pub(crate) rpu_busy: bool,
    /// A newer launcher release, if the startup check found one. Shown in the sidebar, never
    /// as an interrupting dialog (`docs/adr/0012-launcher-self-update-notify-only.md`).
    launcher_update: Option<String>,
    pub(crate) needs_reload: bool,
    dialog: Option<Dialog>,
    /// Whether the current error dialog has been written to the diagnostics log yet.
    dialog_logged: bool,
    saved_until: Option<Instant>,
    want_close: bool,
    launch_result: LaunchSlot,
    pub(crate) window: Weak<AppWindow>,
    pub(crate) models: Models,
    covers: HashMap<&'static str, Image>,
    /// Choice labels per setting id, built once so refreshes hand Slint the same model.
    pub(crate) option_cache: HashMap<String, ModelRc<SharedString>>,
}

/// Open the launcher window and run until it closes. Returns once the player has closed the
/// window or pressed Play (in which case `launch_result` holds what to start).
pub fn run(paths: SharedPaths, launch_result: LaunchSlot) -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    let app = Rc::new(RefCell::new(App::new(paths, launch_result, window.as_weak())));
    app.borrow().attach_models(&window);
    wire(&app, &window);
    pages::settings::wire(&app, &window);
    pages::play::wire(&app, &window);
    pages::campaigns::wire(&app, &window);
    pages::search::wire(&app, &window);
    pages::mods::wire(&app, &window);
    pages::rpu::wire(&app, &window);
    pages::launcher_info::wire(&app, &window);
    app.borrow_mut().refresh();

    let closing = app.clone();
    window.window().on_close_requested(move || {
        // Already busy with another event: closing is the safe default.
        let Ok(mut app) = closing.try_borrow_mut() else { return CloseRequestResponse::HideWindow };
        if app.may_close() {
            return CloseRequestResponse::HideWindow;
        }
        app.refresh();
        CloseRequestResponse::KeepWindowShown
    });

    // Background jobs report through channels; poll them a few times a second.
    let timer = Timer::default();
    let ticking = app.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        if let Ok(mut app) = ticking.try_borrow_mut() {
            app.tick();
        }
    });

    // The pad is read on the UI thread, so its presses go through the same key handling as
    // the keyboard's.
    let pad_timer = Timer::default();
    let mut pad = super::gamepad::Gamepad::new();
    let padding = app.clone();
    let weak = window.as_weak();
    pad_timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
        for input in pad.poll() {
            pad_input(&padding, &weak, input);
        }
        if let Some(window) = weak.upgrade() {
            window.set_pad_connected(pad.connected());
        }
    });

    window.run()
}

/// Run `f` on the app, then save and redraw. If the app is already borrowed (Slint can fire a
/// callback, such as a field losing focus, while another handler is running), `f` runs right
/// after the current handler instead.
pub(crate) fn with_app(app: &Rc<RefCell<App>>, f: impl FnOnce(&mut App) + 'static) {
    if let Ok(mut borrowed) = app.try_borrow_mut() {
        f(&mut borrowed);
        borrowed.after_event();
        return;
    }
    let app = app.clone();
    Timer::single_shot(Duration::ZERO, move || with_app(&app, f));
}

/// Act on one gamepad press: directions and A/B become the keys the window already handles,
/// the bumpers flip pages and Start launches.
fn pad_input(app: &Rc<RefCell<App>>, weak: &Weak<AppWindow>, input: PadInput) {
    use slint::platform::Key;
    let key = match input {
        PadInput::Up => Key::UpArrow,
        PadInput::Down => Key::DownArrow,
        PadInput::Left => Key::LeftArrow,
        PadInput::Right => Key::RightArrow,
        PadInput::Accept => Key::Return,
        PadInput::Back => Key::Escape,
        PadInput::Launch => {
            with_app(app, App::on_play_clicked);
            return;
        }
        PadInput::PreviousPage => {
            with_app(app, |app| app.cycle_page(false));
            return;
        }
        PadInput::NextPage => {
            with_app(app, |app| app.cycle_page(true));
            return;
        }
    };
    if let Some(window) = weak.upgrade() {
        press_key(&window, key);
    }
}

/// Send a key press and release to the window, as if typed.
fn press_key(window: &AppWindow, key: slint::platform::Key) {
    let text = SharedString::from(key);
    window.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    window.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
}

fn wire(app: &Rc<RefCell<App>>, window: &AppWindow) {
    let a = app.clone();
    window.on_navigate(move |key| with_app(&a, move |app| app.navigate(&key)));
    let a = app.clone();
    window.on_search_edited(move |text| with_app(&a, move |app| app.search = text.to_string()));
    let a = app.clone();
    window.on_toggle_only_changed(move || with_app(&a, |app| app.only_changed = !app.only_changed));
    let a = app.clone();
    window.on_launch(move || with_app(&a, App::on_play_clicked));
    let a = app.clone();
    window.on_dialog_confirm(move || with_app(&a, |app| app.close_dialog(true)));
    let a = app.clone();
    window.on_dialog_cancel(move || with_app(&a, |app| app.close_dialog(false)));
    window.on_open_releases(|| super::open::open(crate::backend::self_update::RELEASES_URL));

    // Up/Down outside a control move focus like Shift+Tab/Tab, so the arrow keys (and a
    // D-pad mapped to them) walk through the page.
    let weak = window.as_weak();
    window.global::<FocusMover>().on_step(move |forward| {
        let Some(window) = weak.upgrade() else { return };
        let key = if forward { slint::platform::Key::Tab } else { slint::platform::Key::Backtab };
        press_key(&window, key);
    });
}

fn last_saves(paths: &SharedPaths) -> HashMap<&'static str, SystemTime> {
    CAMPAIGNS.iter().filter_map(|c| Some((c.id, newest_save(paths, c)?))).collect()
}

impl App {
    pub(crate) fn refresh_last_saves(&mut self) {
        self.last_saves = last_saves(&self.paths);
    }

    fn new(paths: SharedPaths, launch_result: LaunchSlot, window: Weak<AppWindow>) -> Self {
        let campaign = active_campaign(&paths);
        let catalog = load_catalog(&paths);
        for err in &catalog.errors {
            log::warning(format_args!("schema error: {err}"));
        }
        let mod_catalog = load_mod_catalog();
        let store = Store::new(&paths, catalog);
        let nav = build_nav(&store.catalog, campaign);
        let play = PlayPage::new(&paths);
        let mods = ModsPage::new(&paths, &mod_catalog, &store.catalog.mod_info, campaign.id);

        let last_saves = last_saves(&paths);
        let mut jobs = Jobs::new();
        jobs.spawn("self-update", |_report| {
            JobOutcome::LauncherUpdateCheck(crate::backend::self_update::check_for_update())
        });

        let covers = CAMPAIGNS.iter().map(|c| (c.id, super::images::from_png(c.cover))).collect();

        App {
            paths,
            campaign,
            store,
            mod_catalog,
            nav,
            current: 0,
            search: String::new(),
            only_changed: false,
            capturing_key: None,
            setting_errors: HashMap::new(),
            jobs,
            job_stages: HashMap::new(),
            play,
            mods,
            campaigns_busy: HashMap::new(),
            campaigns_pending_update: HashMap::new(),
            last_saves,
            fallout1_path_error: None,
            fallout1_autodetect_tried: false,
            rpu_pending_update: None,
            rpu_busy: false,
            launcher_update: None,
            needs_reload: false,
            dialog: None,
            dialog_logged: false,
            saved_until: None,
            want_close: false,
            launch_result,
            window,
            models: Models::new(),
            covers,
            option_cache: HashMap::new(),
        }
    }

    fn attach_models(&self, window: &AppWindow) {
        let m = &self.models;
        window.set_nav(handle(&m.nav));
        window.set_page_settings(handle(&m.settings));
        window.global::<super::PlayApi>().set_saves(handle(&m.saves));
        window.global::<super::CampaignsApi>().set_tiles(handle(&m.tiles));
        window.global::<super::CampaignsApi>().set_steps(handle(&m.steps));
        window.global::<super::SearchApi>().set_hits(handle(&m.hits));
        window.global::<super::ModsApi>().set_installed(handle(&m.mods_installed));
        window.global::<super::ModsApi>().set_available(handle(&m.mods_available));
        window.global::<super::RpuApi>().set_bundled(handle(&m.bundled));
        window.global::<super::LauncherApi>().set_links(handle(&m.links));
        window.global::<super::LauncherApi>().set_about(handle(&m.about));
    }

    /// A campaign's cover art, decoded once at startup.
    pub(crate) fn cover(&self, id: &str) -> Image {
        self.covers.get(id).cloned().unwrap_or_default()
    }

    /// Poll background jobs; redraw only when one reported something.
    fn tick(&mut self) {
        // Outcomes first: a job sends its last stage before its outcome, so a stage can never
        // turn up here after the outcome that clears it.
        let outcomes = self.jobs.poll();
        let stages = self.jobs.poll_stages();
        let flash_expired = self.saved_until.is_some_and(|until| Instant::now() >= until);
        if flash_expired {
            self.saved_until = None;
        }
        if stages.is_empty() && outcomes.is_empty() && !flash_expired {
            return;
        }
        for (key, stage) in stages {
            self.job_stages.insert(key, stage);
        }
        for outcome in outcomes {
            self.handle_job_outcome(outcome);
        }
        self.after_event();
    }

    /// After every event: reload if something on disk changed, write pending settings, then
    /// redraw (or close the window, if the player pressed Play).
    pub(crate) fn after_event(&mut self) {
        if self.needs_reload {
            self.needs_reload = false;
            self.rebuild_everything();
        }
        self.autosave();
        if self.want_close {
            if let Some(window) = self.window.upgrade() {
                let _ = window.hide();
            }
            let _ = slint::quit_event_loop();
            return;
        }
        self.refresh();
    }

    /// Reloads everything for the active campaign: installing or deleting a mod or RPU can
    /// change which settings pages exist, so the page set is rebuilt from scratch. Pending
    /// edits are saved first so a reload never silently discards them.
    fn rebuild_everything(&mut self) {
        self.save_all_best_effort();
        let current_key = self.nav.get(self.current).map(NavEntry::key);

        let catalog = load_catalog(&self.paths);
        for err in &catalog.errors {
            log::warning(format_args!("schema error: {err}"));
        }
        self.mod_catalog = load_mod_catalog();
        self.store = Store::new(&self.paths, catalog);
        self.play = PlayPage::new(&self.paths);
        self.last_saves = last_saves(&self.paths);
        let downloading = std::mem::take(&mut self.mods.busy);
        self.mods = ModsPage::new(&self.paths, &self.mod_catalog, &self.store.catalog.mod_info, self.campaign.id);
        self.mods.busy = downloading;
        self.nav = build_nav(&self.store.catalog, self.campaign);
        self.current = current_key.and_then(|k| self.nav.iter().position(|n| n.key() == k)).unwrap_or(0);
        self.option_cache.clear();
        self.setting_errors.clear();
        self.capturing_key = None;
    }

    fn save_all_best_effort(&mut self) {
        if self.store.dirty_count() > 0 {
            let _ = self.store.save(&self.paths);
        }
        if self.mods.dirty_count() > 0 {
            let _ = self.mods.save(&self.paths);
        }
    }

    fn save_all(&mut self) -> Result<(), String> {
        self.store.save(&self.paths)?;
        self.mods.save(&self.paths)?;
        Ok(())
    }

    fn dirty_count(&self) -> usize {
        self.store.dirty_count() + self.mods.dirty_count()
    }

    /// Settings take effect as soon as they're changed: there's no Save button. Skipped
    /// while an error dialog is up, so a save that keeps failing (a locked config file)
    /// doesn't raise a new dialog on every event.
    fn autosave(&mut self) {
        if self.dirty_count() == 0 || matches!(self.dialog, Some(Dialog { kind: DialogKind::Error, .. })) {
            return;
        }
        match self.save_all() {
            Ok(()) => self.saved_until = Some(Instant::now() + Duration::from_millis(1600)),
            Err(e) => self.show_error("Couldn't save settings", &super::errors::friendly(&e)),
        }
    }

    pub(crate) fn show_error(&mut self, title: &str, message: &str) {
        self.dialog_logged = false;
        self.dialog = Some(Dialog {
            kind: DialogKind::Error,
            title: title.to_string(),
            message: message.to_string(),
            confirm_label: "OK".to_string(),
            cancel_label: String::new(),
            danger: false,
        });
    }

    pub(crate) fn show_info(&mut self, title: &str, message: &str) {
        self.dialog = Some(Dialog {
            kind: DialogKind::Info,
            title: title.to_string(),
            message: message.to_string(),
            confirm_label: "OK".to_string(),
            cancel_label: String::new(),
            danger: false,
        });
    }

    /// Ask before doing `action`. `confirm_label` names what the button does ("Delete save"),
    /// `danger` colors it red for anything that throws something away.
    pub(crate) fn confirm(
        &mut self,
        title: &str,
        message: &str,
        confirm_label: &str,
        danger: bool,
        action: ConfirmAction,
    ) {
        self.dialog = Some(Dialog {
            kind: DialogKind::Confirm(action),
            title: title.to_string(),
            message: message.to_string(),
            confirm_label: confirm_label.to_string(),
            cancel_label: if danger { "Keep it".to_string() } else { "Cancel".to_string() },
            danger,
        });
    }

    fn close_dialog(&mut self, confirmed: bool) {
        let Some(dialog) = self.dialog.take() else { return };
        if let (true, DialogKind::Confirm(action)) = (confirmed, dialog.kind) {
            self.apply_confirm(action);
        }
    }

    /// Open a page by its key, leaving the search results if they're up.
    pub(crate) fn navigate(&mut self, key: &str) {
        self.search.clear();
        if let Some(i) = self.nav.iter().position(|n| n.key() == key) {
            self.current = i;
            self.capturing_key = None;
        }
    }

    /// Move to the next or previous sidebar page, wrapping around at the ends.
    fn cycle_page(&mut self, forward: bool) {
        let count = self.nav.len();
        if count == 0 || self.dialog.is_some() {
            return;
        }
        self.search.clear();
        self.current = if forward { (self.current + 1) % count } else { (self.current + count - 1) % count };
        self.capturing_key = None;
    }

    /// The search text, lowercased, once it's long enough to search for: one letter matches
    /// nearly everything.
    fn active_search(&self) -> Option<String> {
        let search = self.search.trim().to_lowercase();
        (search.chars().count() >= 2).then_some(search)
    }

    /// Asks first when there's something unsaved, since switching reloads every page.
    pub(crate) fn request_switch_campaign(&mut self, campaign: &'static Campaign) {
        if campaign.id == self.campaign.id {
            return;
        }
        if self.dirty_count() > 0 {
            self.confirm(
                "Switch campaign",
                &format!(
                    "Switch to {}? Your changes are saved first, but if that save fails they'll be lost.",
                    campaign.name
                ),
                "Switch",
                false,
                ConfirmAction::SwitchCampaign(campaign),
            );
        } else {
            self.switch_campaign(campaign);
        }
    }

    pub(crate) fn switch_campaign(&mut self, campaign: &'static Campaign) {
        self.save_all_best_effort();
        activate(&self.paths, campaign);
        log::info(format_args!("switched campaign to {} ({})", campaign.name, campaign.id));
        log::set_fact("campaign", campaign.id);
        log::set_fact("game folder", self.paths.game_dir().display().to_string());
        self.campaign = campaign;
        self.remember_campaign();
        self.rebuild_everything();
    }

    /// Open this campaign again next time. One that isn't installed yet is only being looked
    /// at, so it's remembered once its install finishes.
    fn remember_campaign(&self) {
        if !self.campaign.is_installed(&self.paths) {
            return;
        }
        if let Ok(mut prefs) = launcher_prefs(&self.paths) {
            let _ = save_last_campaign_id(&mut prefs, self.campaign.id);
        }
    }

    pub(crate) fn is_ready(&self) -> bool {
        readiness(&self.paths, self.campaign) == Readiness::Ready
    }

    /// What closing the launcher right now would cut short, for the player to read: one
    /// "name (stage)" per job that changes files. Update checks and verifying only read, so
    /// they don't count.
    fn unfinished_work(&self) -> Vec<String> {
        let mut work: Vec<String> = self
            .job_stages
            .iter()
            .filter(|(_, stage)| !matches!(stage.as_str(), "Checking\u{2026}" | "Verifying\u{2026}"))
            .map(|(key, stage)| {
                format!("{} ({})", self.job_name(key), stage.trim_end_matches('\u{2026}').to_lowercase())
            })
            .collect();
        work.sort();
        work
    }

    /// The player's name for a job key: a campaign id, a mod id, "rpu" or "ettu-f1".
    fn job_name(&self, key: &str) -> String {
        match key {
            "rpu" => "Restoration Project".to_string(),
            "ettu-f1" => "Fallout 1 data".to_string(),
            _ => by_id(key)
                .map(|c| c.name.to_string())
                .or_else(|| self.mod_catalog.iter().find(|e| e.id == key).map(|e| e.name.clone()))
                .unwrap_or_else(|| key.to_string()),
        }
    }

    /// Every job runs inside this process, so starting the game or closing the window stops
    /// it. Ask first; returns whether it asked.
    fn ask_about_unfinished_work(&mut self, consequence: &str, confirm_label: &str, action: ConfirmAction) -> bool {
        let work = self.unfinished_work();
        if work.is_empty() {
            return false;
        }
        self.confirm(
            "Stop what's still running?",
            &format!("{consequence}\n\nStill running:\n\u{2022} {}", work.join("\n\u{2022} ")),
            confirm_label,
            true,
            action,
        );
        if let Some(dialog) = &mut self.dialog {
            dialog.cancel_label = "Keep waiting".to_string();
        }
        true
    }

    /// Whether the window may close now; if not, a dialog asks about the running jobs.
    fn may_close(&mut self) -> bool {
        !self.ask_about_unfinished_work("Closing the launcher stops it.", "Close anyway", ConfirmAction::CloseAnyway)
    }

    /// The launch button, F5 or a controller's Start: start the game, or show what's left to
    /// set up if it can't start yet.
    pub(crate) fn on_play_clicked(&mut self) {
        self.request_launch(false);
    }

    /// "Main menu": start without loading the picked save.
    pub(crate) fn on_play_menu_clicked(&mut self) {
        self.request_launch(true);
    }

    fn request_launch(&mut self, to_main_menu: bool) {
        // F5 and Start get here from anywhere, even with a dialog open.
        if self.dialog.is_some() {
            return;
        }
        if !self.is_ready() {
            self.navigate("play");
            return;
        }
        if self.dirty_count() > 0
            && let Err(e) = self.save_all()
        {
            self.show_error("Couldn't save settings", &super::errors::friendly(&e));
            return;
        }
        if self.ask_about_unfinished_work(
            "Starting the game closes the launcher and stops it.",
            "Stop and play",
            ConfirmAction::LaunchAnyway { to_main_menu },
        ) {
            return;
        }
        self.launch(to_main_menu);
    }

    /// Hand the picked save, or the main menu, to `main` and close the window.
    fn launch(&mut self, to_main_menu: bool) {
        let mode = if to_main_menu { "menu".to_string() } else { self.play.mode.clone() };
        log::info(format_args!("play pressed: mode {mode}, slot {:?}", self.play.slot));
        *self.launch_result.borrow_mut() = Some(LaunchRequest { mode, slot: self.play.slot });
        self.want_close = true;
    }

    fn apply_confirm(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::SwitchCampaign(campaign) => self.switch_campaign(campaign),
            ConfirmAction::AddCampaignToSteam(campaign) => pages::campaigns::add_to_steam_now(self, campaign),
            ConfirmAction::UninstallCampaign(campaign) => pages::campaigns::uninstall_now(self, campaign),
            ConfirmAction::RepairCampaign(campaign) => pages::campaigns::start_install(self, campaign),
            ConfirmAction::UninstallRpu => {
                delete_rpu(&self.paths);
                self.needs_reload = true;
            }
            ConfirmAction::DeleteMod { dat, extra, catalog_id, extract_to } => {
                pages::mods::delete_mod_now(self, &dat, &extra, catalog_id, extract_to);
            }
            ConfirmAction::LaunchAnyway { to_main_menu } => self.launch(to_main_menu),
            ConfirmAction::CloseAnyway => self.want_close = true,
            ConfirmAction::DeleteSave(slot) => pages::play::delete_save_now(self, slot),
        }
    }

    fn handle_job_outcome(&mut self, outcome: JobOutcome) {
        match outcome {
            JobOutcome::CampaignInstall(id, result) => {
                self.campaigns_busy.remove(id);
                self.job_stages.remove(id);
                let Some(campaign) = by_id(id) else { return };
                match result {
                    // Its settings pages and saves only exist now.
                    Ok(()) if campaign.id == self.campaign.id => {
                        self.remember_campaign();
                        self.needs_reload = true;
                    }
                    Ok(()) => self.confirm(
                        &format!("{} is installed", campaign.name),
                        "Switch to it now?",
                        "Switch",
                        false,
                        ConfirmAction::SwitchCampaign(campaign),
                    ),
                    Err(e) => self
                        .show_error("Install failed", &format!("{}: {}", campaign.name, super::errors::friendly(&e))),
                }
            }
            JobOutcome::Fallout1Extract(result) => {
                self.campaigns_busy.remove("ettu-f1");
                self.job_stages.remove("ettu-f1");
                match result {
                    Ok(()) => self.show_info("Fallout 1's data is extracted", "Et Tu is ready to play."),
                    Err(e) => self.show_error("Extraction failed", &super::errors::friendly(&e)),
                }
            }
            JobOutcome::RpuInstall(result) => {
                self.rpu_busy = false;
                self.job_stages.remove("rpu");
                match result {
                    Ok(()) => self.needs_reload = true,
                    Err(e) => self
                        .show_error("Install failed", &format!("Restoration Project: {}", super::errors::friendly(&e))),
                }
            }
            JobOutcome::RpuUpdateCheck(version) => {
                self.rpu_busy = false;
                self.job_stages.remove("rpu");
                match version {
                    Some(v) => self.rpu_pending_update = Some(v),
                    None => self.show_info("Restoration Project", "You have the latest version."),
                }
            }
            JobOutcome::CampaignUpdateCheck(id, version) => {
                self.campaigns_busy.remove(id);
                self.job_stages.remove(id);
                if let Some(v) = version {
                    self.campaigns_pending_update.insert(id, v);
                } else {
                    let name = by_id(id).map_or(id, |c| c.name);
                    self.show_info(name, "You have the latest version.");
                }
            }
            JobOutcome::CampaignVerify(id, report) => pages::campaigns::on_verify_done(self, id, &report),
            JobOutcome::CampaignUninstall(id, result) => pages::campaigns::on_uninstall_done(self, id, result),
            JobOutcome::ModInstall(id, result) => pages::mods::on_install_done(self, &id, result),
            JobOutcome::ModUpdateCheck(id, version) => pages::mods::on_update_check_done(self, id, version),
            JobOutcome::LauncherUpdateCheck(version) => self.launcher_update = version,
        }
    }

    /// The schema pages called `names`, in that order, skipping any that don't exist.
    pub(crate) fn schema_pages(&self, names: &[&str]) -> Vec<Page> {
        names.iter().filter_map(|name| self.store.catalog.pages.iter().find(|p| p.name == *name).cloned()).collect()
    }

    /// Push the whole state into the window.
    pub(crate) fn refresh(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        self.refresh_shell(&window);
        self.refresh_launch_bar(&window);
        self.refresh_dialog(&window);

        if let Some(search) = self.active_search() {
            window.set_current("search".into());
            pages::search::refresh(self, &window, &search);
            return;
        }
        let key = self.nav.get(self.current).map_or_default(NavEntry::key);
        window.set_current(key.clone().into());
        match key.as_str() {
            "play" => {
                pages::campaigns::refresh(self, &window);
                pages::play::refresh(self, &window);
            }
            "mods" => pages::mods::refresh(self, &window),
            "rpu" => {
                pages::rpu::refresh(self, &window);
                let rows = pages::settings::page_rows(self, &["Restoration Project", "Unofficial Patch"]);
                sync(&self.models.settings, rows);
            }
            "launcher" => {
                pages::launcher_info::refresh(self, &window);
                let rows = pages::settings::page_rows(self, &["Launcher"]);
                sync(&self.models.settings, rows);
            }
            _ => self.refresh_settings_page(&window),
        }
    }

    /// Essentials or one of the schema's own pages, with its "only changed" filter.
    fn refresh_settings_page(&mut self, window: &AppWindow) {
        let (title, sections, intro) = match self.nav.get(self.current) {
            Some(NavEntry::Essentials) => {
                let intro = "The settings most players change. Everything else is on the pages below.";
                ("Essentials".to_string(), pages::settings::essentials(self), intro.to_string())
            }
            Some(NavEntry::Settings(name)) => {
                let pages = self.schema_pages(&[name.as_str()]);
                let intro = pages.first().map_or_default(|p| p.intro.clone());
                (name.clone(), pages.into_iter().flat_map(|p| p.groups).collect(), intro)
            }
            _ => return,
        };
        let changed = pages::settings::count_changed(self, &sections);
        let rows = if self.only_changed {
            let only = pages::settings::keep_changed(self, sections);
            pages::settings::rows(self, &only)
        } else {
            pages::settings::rows(self, &sections)
        };
        let note = if self.only_changed && changed == 0 {
            "Nothing here differs from its default.".to_string()
        } else {
            intro
        };
        window.set_page_title(title.into());
        window.set_page_note(note.into());
        window.set_page_changed(i32::try_from(changed).unwrap_or(i32::MAX));
        window.set_only_changed(self.only_changed);
        sync(&self.models.settings, rows);
    }

    fn refresh_shell(&self, window: &AppWindow) {
        let accent = super::images::color_from_hex(self.campaign.accent);
        window.global::<Theme>().set_accent(accent);
        window.set_campaign_badge(self.campaign.badge.into());
        window.set_campaign_name(self.campaign.name.to_uppercase().into());
        window.set_campaign_cover(self.cover(self.campaign.id));
        let readiness = readiness(&self.paths, self.campaign);
        let subtitle = match readiness {
            Readiness::NoGameFiles => "Game files not found".to_string(),
            Readiness::NotInstalled => "Not installed".to_string(),
            Readiness::NeedsFallout1Data => "Needs Fallout 1's data".to_string(),
            Readiness::Ready if !self.store.catalog.headlines.is_empty() => {
                self.store.catalog.headlines.join(" \u{b7} ")
            }
            Readiness::Ready if self.campaign.id == "ce" => "Community Edition".to_string(),
            Readiness::Ready => "Ready to play".to_string(),
        };
        window.set_campaign_subtitle(subtitle.into());
        window.set_campaign_warn(readiness != Readiness::Ready);
        window.set_version(env!("CARGO_PKG_VERSION").into());
        window.set_update(self.launcher_update.clone().unwrap_or_default().into());
        window.set_saved_flash(self.saved_until.is_some());
        window.set_search(self.search.clone().into());

        let mut last_header = "";
        let mut nav_items = Vec::new();
        for entry in &self.nav {
            let header = match entry {
                NavEntry::Play | NavEntry::Mods | NavEntry::Rpu => "",
                NavEntry::Essentials | NavEntry::Settings(_) | NavEntry::Launcher => "SETTINGS",
            };
            let shown_header = if header == last_header { "" } else { header };
            last_header = header;
            nav_items.push(NavItem {
                key: entry.key().into(),
                label: entry.label().to_uppercase().into(),
                header: shown_header.into(),
                attention: self.nav_needs_attention(entry),
            });
        }
        sync(&self.models.nav, nav_items);
    }

    /// Whether a nav entry needs the player's attention: its label turns amber with `[!]`.
    fn nav_needs_attention(&self, entry: &NavEntry) -> bool {
        match entry {
            NavEntry::Play => !self.is_ready(),
            NavEntry::Rpu => self.rpu_pending_update.is_some(),
            _ => false,
        }
    }

    /// The launch bar says exactly what the button starts: which save, or the main menu, or
    /// what has to happen first.
    fn refresh_launch_bar(&mut self, window: &AppWindow) {
        let ready = self.is_ready();
        let mut thumb = None;
        let (label, title, detail) = if !ready {
            (
                "FINISH SETUP".to_string(),
                format!("{} isn't ready to play yet", self.campaign.name),
                self.job_stages
                    .get(self.campaign.id)
                    .cloned()
                    .unwrap_or_else(|| "The Play page shows what's left to do.".to_string()),
            )
        } else if let Some(save) = self.play.selected().cloned() {
            thumb = self.play.thumbnail(&save);
            let which = if self.play.is_latest() { "Latest save".to_string() } else { format!("Slot {}", save.slot) };
            let ago = pages::play::time_ago(save.mtime.elapsed().unwrap_or_default());
            (
                self.play.launch_label(),
                format!("{} \u{b7} {}", save.name, save.location),
                format!("{which} \u{b7} {} \u{b7} saved {ago}", save.game_date),
            )
        } else {
            (
                self.play.launch_label(),
                format!("{} \u{b7} main menu", self.campaign.name),
                "Start a new game, or load a save in-game.".to_string(),
            )
        };
        window.set_launch_label(label.into());
        window.set_launch_title(title.into());
        window.set_launch_detail(detail.into());
        window.set_launch_warn(!ready);
        window.set_launch_has_thumb(thumb.is_some());
        window.set_launch_thumb(thumb.unwrap_or_default());
    }

    fn refresh_dialog(&mut self, window: &AppWindow) {
        let Some(dialog) = &self.dialog else {
            window.set_dialog_open(false);
            return;
        };
        if matches!(dialog.kind, DialogKind::Error) && !self.dialog_logged {
            log::error(format_args!("error shown to the player: {}: {}", dialog.title, dialog.message));
            self.dialog_logged = true;
        }
        let kind = match dialog.kind {
            DialogKind::Error => "error",
            DialogKind::Info => "info",
            DialogKind::Confirm(_) => "confirm",
        };
        window.set_dialog_kind(kind.into());
        window.set_dialog_title(dialog.title.clone().into());
        window.set_dialog_message(dialog.message.clone().into());
        window.set_dialog_confirm_label(dialog.confirm_label.clone().into());
        window.set_dialog_cancel_label(dialog.cancel_label.clone().into());
        window.set_dialog_danger(dialog.danger);
        window.set_dialog_open(true);
    }

    /// Copy `text` to the clipboard (through a hidden text field in the window: Slint has no
    /// clipboard call of its own).
    pub(crate) fn copy_text(&self, text: &str) {
        if let Some(window) = self.window.upgrade() {
            window.invoke_copy_to_clipboard(text.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpu_entry_only_shows_for_ce() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = crate::backend::paths::Paths::new(tmp.path().to_path_buf());
        let catalog = load_catalog(&paths);
        let ce = by_id("ce").unwrap();
        let nevada = by_id("nevada").unwrap();
        assert!(build_nav(&catalog, ce).iter().any(|e| matches!(e, NavEntry::Rpu)));
        assert!(!build_nav(&catalog, nevada).iter().any(|e| matches!(e, NavEntry::Rpu)));
    }

    #[test]
    fn nested_schema_pages_get_no_entry_of_their_own() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = crate::backend::paths::Paths::new(tmp.path().to_path_buf());
        let catalog = load_catalog(&paths);
        let nav = build_nav(&catalog, by_id("ce").unwrap());
        for entry in &nav {
            if let NavEntry::Settings(name) = entry {
                assert!(!NESTED_PAGES.contains(&name.as_str()), "{name} should be nested");
            }
        }
    }
}
