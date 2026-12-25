//! The campaign parts of the Play page (see `GLOSSARY.md`): the tiles that switch between
//! campaigns, the setup steps shown until the active one can be played (installing it, and Et
//! Tu's Fallout 1 data), and the Manage panel, where it's updated, checked for missing or
//! damaged files (`backend::campaign_files`) and removed again.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::ComponentHandle;

use crate::backend::campaign_files::{self, Problem, UninstallResult, VerifyReport};
use crate::backend::campaigns::{CAMPAIGNS, Campaign, by_id, installed_campaigns};
use crate::backend::launch_option::steam_launch_option;
use crate::backend::log;
use crate::backend::paths::Paths;
use crate::backend::readiness::{Readiness, readiness};
use crate::backend::steam_shortcuts::add_campaign_to_steam;
use crate::backend::{ce_install, ettu_install, nevada_install, sonora_install};
use crate::gui::app::{App, ConfirmAction, with_app};
use crate::gui::jobs::JobOutcome;
use crate::gui::models::sync;
use crate::gui::pages::play::time_ago;
use crate::gui::{AppWindow, CampaignTile, CampaignsApi, SetupStep};

/// What each campaign is, in a player's words.
fn description(id: &str) -> &'static str {
    match id {
        "ce" => "Runs the original Fallout 2 on modern systems. Your own game files aren't changed.",
        "ettu" => {
            "Fallout 1, rebuilt inside the Fallout 2 engine. It also needs data from a copy of Fallout 1 you own."
        }
        "sonora" => "A standalone total conversion set in post-war Sonora, Mexico. No other game needed.",
        "nevada" => "A standalone total conversion set in Nevada (English translation). No other game needed.",
        _ => "",
    }
}

/// A campaign's installer: downloads and unpacks it, reporting each stage via the callback.
type Installer = fn(&Paths, &dyn Fn(&str)) -> Result<(), String>;

fn install_fn(id: &'static str) -> Installer {
    match id {
        "ce" => ce_install::install_ce,
        "ettu" => ettu_install::install_ettu,
        "sonora" => sonora_install::install_sonora,
        "nevada" => nevada_install::install_nevada,
        _ => unreachable!("every registered campaign id has an installer"),
    }
}

fn check_for_update_fn(id: &'static str) -> fn(&Paths) -> Option<String> {
    match id {
        "ce" => ce_install::check_for_update,
        "ettu" => ettu_install::check_for_update,
        "sonora" => sonora_install::check_for_update,
        "nevada" => nevada_install::check_for_update,
        _ => unreachable!("every registered campaign id has an installer"),
    }
}

pub fn refresh(app: &mut App, window: &AppWindow) {
    let api = window.global::<CampaignsApi>();
    let campaign = app.campaign;
    let state = readiness(&app.paths, campaign);
    if state == Readiness::NeedsFallout1Data {
        maybe_autodetect_fallout1(app);
    }
    let tiles = CAMPAIGNS.iter().map(|c| tile(app, c)).collect();
    sync(&app.models.tiles, tiles);
    let steps = setup_steps(app, state);
    sync(&app.models.steps, steps);

    api.set_name(campaign.name.into());
    api.set_installed(campaign.is_installed(&app.paths));
    api.set_ready(state == Readiness::Ready);
    api.set_busy(app.campaigns_busy.contains_key(campaign.id));
    api.set_stage(stage(app, campaign.id).into());
    api.set_setup_title(setup_title(campaign, state).into());
    api.set_update(app.campaigns_pending_update.get(campaign.id).cloned().unwrap_or_default().into());
    api.set_can_add_to_steam(matches!(campaign.id, "sonora" | "nevada"));
    let steam_option = if campaign.id == "ettu" { steam_launch_option(Some("ettu")).0 } else { String::new() };
    api.set_steam_option(steam_option.into());
    api.set_f1_error(app.fallout1_path_error.clone().unwrap_or_default().into());
}

/// What a running job says it's doing right now.
fn stage(app: &App, key: &str) -> String {
    app.job_stages
        .get(key)
        .or_else(|| app.campaigns_busy.get(key))
        .cloned()
        .unwrap_or_else(|| "Working\u{2026}".to_string())
}

fn tile(app: &App, campaign: &'static Campaign) -> CampaignTile {
    let state = readiness(&app.paths, campaign);
    let update = app.campaigns_pending_update.contains_key(campaign.id);
    let last_save = app.last_saves.get(campaign.id);
    let (status, warn) = if app.campaigns_busy.contains_key(campaign.id) {
        (stage(app, campaign.id), false)
    } else {
        match state {
            Readiness::NoGameFiles => ("Game files not found".to_string(), true),
            Readiness::NotInstalled => ("Not installed".to_string(), false),
            Readiness::NeedsFallout1Data => ("Needs Fallout 1's data".to_string(), true),
            Readiness::Ready if update => ("Update available".to_string(), true),
            Readiness::Ready => {
                let status = match last_save {
                    Some(saved) => format!("Last save {}", time_ago(saved.elapsed().unwrap_or_default())),
                    None => "Ready to play".to_string(),
                };
                (status, false)
            }
        }
    };
    CampaignTile {
        id: campaign.id.into(),
        name: campaign.name.into(),
        status: status.into(),
        warn,
        installed: campaign.is_installed(&app.paths),
        current: campaign.id == app.campaign.id,
        cover: app.cover(campaign.id),
    }
}

fn setup_title(campaign: &Campaign, state: Readiness) -> String {
    match state {
        Readiness::NoGameFiles => "This isn't a Fallout 2 folder".to_string(),
        Readiness::NotInstalled => format!("Set up {}", campaign.name),
        Readiness::NeedsFallout1Data => format!("One step left before you can play {}", campaign.name),
        Readiness::Ready => String::new(),
    }
}

/// What it takes to play the active campaign, done steps included, in order.
fn setup_steps(app: &App, state: Readiness) -> Vec<SetupStep> {
    let campaign = app.campaign;
    let mut steps = Vec::new();
    if campaign.id == "ce" {
        steps.push(SetupStep {
            title: "Your Fallout 2 game files".into(),
            detail: if state == Readiness::NoGameFiles {
                "Close the launcher, move it into the folder that has master.dat and critter.dat, and start it there."
                    .into()
            } else {
                "".into()
            },
            done: state != Readiness::NoGameFiles,
            active: state == Readiness::NoGameFiles,
            ..Default::default()
        });
    }
    let installed = !matches!(state, Readiness::NoGameFiles | Readiness::NotInstalled);
    steps.push(SetupStep {
        kind: "install".into(),
        title: if campaign.id == "ce" { "Community Edition engine".into() } else { campaign.name.into() },
        detail: if installed { "Installed.".into() } else { description(campaign.id).into() },
        done: installed,
        active: state == Readiness::NotInstalled,
        busy: app.campaigns_busy.contains_key(campaign.id),
        stage: stage(app, campaign.id).into(),
    });
    if campaign.id == "ettu" {
        steps.push(SetupStep {
            kind: "fallout1".into(),
            title: "Your Fallout 1 data".into(),
            detail: "Pick MASTER.DAT from a copy of Fallout 1 you own. Its data is extracted once.".into(),
            done: state == Readiness::Ready,
            active: state == Readiness::NeedsFallout1Data,
            busy: app.campaigns_busy.contains_key("ettu-f1"),
            stage: stage(app, "ettu-f1").into(),
        });
    }
    // Only once there's a config file to change it in.
    if app.paths.ci_path("fallout2.cfg", None).is_file() {
        let size = app.store.value("cfg:screen:resolution_x|resolution_y").replace('x', " \u{d7} ");
        steps.push(SetupStep {
            kind: "screen".into(),
            title: "Check your screen size (optional)".into(),
            detail: format!("Now {size}.").into(),
            active: true,
            ..Default::default()
        });
    }
    steps
}

pub fn wire(app: &Rc<RefCell<App>>, window: &AppWindow) {
    let api = window.global::<CampaignsApi>();
    let a = app.clone();
    api.on_select(move |id| {
        with_app(&a, move |app| {
            if let Some(campaign) = by_id(&id) {
                app.request_switch_campaign(campaign);
            }
        });
    });
    let a = app.clone();
    api.on_install(move || with_active(&a, start_install));
    let a = app.clone();
    api.on_check_update(move || with_active(&a, start_check_or_update));
    let a = app.clone();
    api.on_verify(move || with_active(&a, start_verify));
    let a = app.clone();
    api.on_uninstall(move || with_active(&a, request_uninstall));
    let a = app.clone();
    api.on_add_to_steam(move || with_active(&a, request_add_to_steam));
    let a = app.clone();
    api.on_choose_screen(move || with_app(&a, |app| app.navigate("essentials")));
    let a = app.clone();
    api.on_f1_browse(move || with_app(&a, browse_for_fallout1_master_dat));
    let a = app.clone();
    api.on_f1_extract(move || with_app(&a, start_fallout1_extract));
    let a = app.clone();
    api.on_f1_already_done(move || with_app(&a, mark_fallout1_done));
    let a = app.clone();
    api.on_copy(move |text| with_app(&a, move |app| app.copy_text(&text)));
}

/// Run `action` on the active campaign, the one the Play page is showing.
fn with_active(app: &Rc<RefCell<App>>, action: fn(&mut App, &'static Campaign)) {
    with_app(app, move |app| action(app, app.campaign));
}

/// The player extracted Fallout 1's data without the launcher's help.
fn mark_fallout1_done(app: &mut App) {
    match ettu_install::mark_fallout1_data_extracted(&app.paths) {
        Ok(()) => app.fallout1_path_error = None,
        Err(e) => app.show_error("Couldn't save that", &crate::gui::errors::friendly(&e)),
    }
}

fn f1_path(app: &App) -> String {
    app.window.upgrade().map_or_default(|w| w.global::<CampaignsApi>().get_f1_path().to_string())
}

fn set_f1_path(app: &App, path: &str) {
    if let Some(window) = app.window.upgrade() {
        window.global::<CampaignsApi>().set_f1_path(path.into());
    }
}

/// Sonora and Nevada have no Steam app of their own, so offer to add the launcher as a
/// non-Steam game that opens straight into the campaign.
fn request_add_to_steam(app: &mut App, campaign: &'static Campaign) {
    app.confirm(
        "Add to Steam",
        &format!(
            "Add this launcher to your Steam library as a non-Steam game that opens {}? This edits \
             Steam's shortcuts.vdf, after backing it up.",
            campaign.name
        ),
        "Add to Steam",
        false,
        ConfirmAction::AddCampaignToSteam(campaign),
    );
}

pub(crate) fn start_install(app: &mut App, campaign: &'static Campaign) {
    app.campaigns_busy.insert(campaign.id, "Installing\u{2026}".to_string());
    app.job_stages.insert(campaign.id.to_string(), "Downloading\u{2026}".to_string());
    let target = *campaign;
    let installer = install_fn(campaign.id);
    app.jobs.spawn(campaign.id, move |report| {
        let paths = crate::gui::jobs::fresh_paths(target);
        let result = installer(&paths, report).inspect(|()| {
            crate::backend::shared_settings::seed_new_campaign(&paths, &target);
            record_install_manifest(&paths, &target);
        });
        JobOutcome::CampaignInstall(target.id, result)
    });
}

/// Either re-runs the installer (if a check already found a newer release pending) or kicks
/// off that check - same two-step shape as `pages::rpu::on_action`, which this mirrors so a
/// "Check for updates" click never silently reinstalls something the user didn't ask for.
fn start_check_or_update(app: &mut App, campaign: &'static Campaign) {
    if app.campaigns_pending_update.remove(campaign.id).is_some() {
        start_install(app, campaign);
        return;
    }
    app.campaigns_busy.insert(campaign.id, "Checking\u{2026}".to_string());
    let target = *campaign;
    let check = check_for_update_fn(campaign.id);
    app.jobs.spawn(campaign.id, move |_report| {
        let paths = crate::gui::jobs::fresh_paths(target);
        JobOutcome::CampaignUpdateCheck(target.id, check(&paths))
    });
}

/// Fallout 1 and Fallout 2 are usually sibling folders under the same Steam `common/`
/// directory (e.g. `.../common/Fallout 1` next to `.../common/Fallout 2`). Tried once per
/// session, the first time this card is shown with an empty path field - doesn't re-run on
/// every frame, and never overwrites something the player already typed or picked.
fn maybe_autodetect_fallout1(app: &mut App) {
    if app.fallout1_autodetect_tried {
        return;
    }
    app.fallout1_autodetect_tried = true;
    if f1_path(app).trim().is_empty()
        && let Some(master_dat) = detect_fallout1_master_dat(&app.paths)
    {
        set_f1_path(app, &master_dat.to_string_lossy());
    }
}

/// Best-effort guess at a sibling Fallout 1 install's MASTER.DAT - `None` when nothing in
/// the game's parent directory matches. The "Browse..." file dialog is always available
/// regardless, so a missed or wrong guess here is never a dead end.
fn detect_fallout1_master_dat(paths: &Paths) -> Option<PathBuf> {
    let game_dir = paths.launcher_dir();
    let parent = game_dir.parent()?;
    let mut siblings: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path != game_dir)
        .collect();
    siblings.sort();
    siblings.into_iter().find_map(|dir| {
        let candidate = paths.ci_path("MASTER.DAT", Some(&dir));
        // Fallout 2 has a master.dat too, so skip a second copy of it.
        let is_fallout2 = ["fallout2.exe", "fallout2-ce", "fallout2.cfg"]
            .iter()
            .any(|name| paths.ci_path(name, Some(&dir)).is_file());
        (candidate.is_file() && !is_fallout2).then_some(candidate)
    })
}

/// Open a native "pick a file" dialog for Fallout 1's MASTER.DAT, starting from the
/// autodetected folder (or the directory of whatever's already typed) when there is one.
fn browse_for_fallout1_master_dat(app: &mut App) {
    let mut dialog =
        rfd::FileDialog::new().set_title("Locate Fallout 1's MASTER.DAT").add_filter("MASTER.DAT", &["dat", "DAT"]);
    let typed = f1_path(app);
    let start_dir = Path::new(typed.trim())
        .parent()
        .filter(|dir| dir.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| app.paths.launcher_dir().parent().map(Path::to_path_buf));
    if let Some(dir) = start_dir {
        dialog = dialog.set_directory(dir);
    }
    if let Some(path) = dialog.pick_file() {
        set_f1_path(app, &path.to_string_lossy());
        app.fallout1_path_error = None;
    }
}

fn start_fallout1_extract(app: &mut App) {
    let typed = f1_path(app);
    if typed.trim().is_empty() {
        app.fallout1_path_error = Some("Enter the path to Fallout 1's MASTER.DAT first, or use Browse.".to_string());
        return;
    }
    app.fallout1_path_error = None;
    let master_dat = PathBuf::from(typed.trim());
    let target = *by_id("ettu").expect("\"ettu\" is a registered campaign");
    app.campaigns_busy.insert("ettu-f1", "Extracting\u{2026}".to_string());
    app.job_stages.insert("ettu-f1".to_string(), "Extracting\u{2026}".to_string());
    app.jobs.spawn("ettu-f1", move |_report| {
        let paths = crate::gui::jobs::fresh_paths(target);
        let result = ettu_install::extract_fallout1_data(&paths, &master_dat);
        if result.is_ok()
            && let Err(e) = campaign_files::refresh_manifest_sizes(&paths, &target)
        {
            log::warning(format_args!("couldn't update Et Tu's file list after extracting: {e}"));
        }
        JobOutcome::Fallout1Extract(result)
    });
}

pub(crate) fn add_to_steam_now(app: &mut App, campaign: &'static Campaign) {
    match add_campaign_to_steam(campaign) {
        Ok(_) => {
            app.show_info("Added to Steam", "Restart Steam to see it in your library, under non-Steam games.");
        }
        Err(e) => app.show_error("Couldn't add to Steam", &crate::gui::errors::friendly(&e)),
    }
}

/// Record which files an install just put down, for "Verify files" later. A failure here
/// only costs verify its manifest checks, so it's logged rather than failing the install.
pub(crate) fn record_install_manifest(paths: &Paths, campaign: &Campaign) {
    if let Err(e) = campaign_files::record_manifest(paths, campaign) {
        log::warning(format_args!("couldn't record {}'s file list: {e}", campaign.name));
    }
}

fn start_verify(app: &mut App, campaign: &'static Campaign) {
    app.campaigns_busy.insert(campaign.id, "Verifying\u{2026}".to_string());
    app.job_stages.insert(campaign.id.to_string(), "Verifying\u{2026}".to_string());
    let target = *campaign;
    app.jobs.spawn(campaign.id, move |_report| {
        let paths = crate::gui::jobs::fresh_paths(target);
        JobOutcome::CampaignVerify(target.id, campaign_files::verify(&paths, &target))
    });
}

/// At most this many problems are listed in a dialog; the rest are summed up as "and N more".
const MAX_LISTED_PROBLEMS: usize = 8;

fn problem_list(problems: &[&Problem]) -> String {
    let mut lines: Vec<String> =
        problems.iter().take(MAX_LISTED_PROBLEMS).map(|p| format!("\u{2022} {}", p.describe())).collect();
    if problems.len() > MAX_LISTED_PROBLEMS {
        lines.push(format!("\u{2022} \u{2026}and {} more", problems.len() - MAX_LISTED_PROBLEMS));
    }
    lines.join("\n")
}

pub(crate) fn on_verify_done(app: &mut App, id: &'static str, report: &VerifyReport) {
    app.campaigns_busy.remove(id);
    app.job_stages.remove(id);
    let Some(campaign) = by_id(id) else { return };
    log::info(format_args!("verify {id}: {} problem(s) in {} file(s)", report.problems.len(), report.files_checked));

    if report.problems.is_empty() {
        let mut message = format!("No missing or damaged files found ({} checked).", report.files_checked);
        if !report.had_manifest {
            message.push_str(
                " This install predates the launcher's file list, so only the engine and game archives \
                 were checked. Reinstalling or updating it once enables the full check.",
            );
        }
        app.show_info(&format!("{}: install looks good", campaign.name), &message);
        return;
    }

    let fixable: Vec<&Problem> = report.problems.iter().filter(|p| p.repairable).collect();
    let unfixable: Vec<&Problem> = report.problems.iter().filter(|p| !p.repairable).collect();
    let own_game_note = "These are your own Fallout 2 game files, which this launcher can't download. \
                         Use Steam's or GOG's \"Verify integrity of game files\" to restore them.";

    if !report.any_repairable() {
        app.show_error(
            &format!("{}: problems found", campaign.name),
            &format!("{}\n\n{own_game_note}", problem_list(&unfixable)),
        );
        return;
    }

    let settings_note = if campaign.subdir.is_empty() {
        "Your game files, saves and settings aren't touched."
    } else {
        "Your saves are kept, but this campaign's settings may go back to their defaults."
    };
    let cant_fix = if unfixable.is_empty() {
        String::new()
    } else {
        format!("\n\nRepair can't fix these:\n{}\n{own_game_note}", problem_list(&unfixable))
    };
    let message = format!(
        "{}\n\nRepair downloads {} again and rewrites its files. {settings_note}{cant_fix}",
        problem_list(&fixable),
        campaign.name
    );
    app.confirm(
        &format!("Repair {}?", campaign.name),
        &message,
        "Repair",
        false,
        ConfirmAction::RepairCampaign(campaign),
    );
}

fn request_uninstall(app: &mut App, campaign: &'static Campaign) {
    if campaign.id == "ettu" && app.campaigns_busy.contains_key("ettu-f1") {
        app.show_info("Still extracting", "Wait until Fallout 1's data is extracted, then uninstall.");
        return;
    }
    let message = if campaign.subdir.is_empty() {
        "Remove the Community Edition engine (fallout2-ce and ce.dat) from your Fallout 2 folder? \
         Your Fallout 2 game files, saves, Restoration Project and mods stay where they are. You'll \
         need to install CE again before you can play Fallout 2 from this launcher."
            .to_string()
    } else {
        let folder = campaign.root(&app.paths).display().to_string();
        match campaign_files::save_slot_count(&app.paths, campaign) {
            0 => format!(
                "Delete {} and everything in {folder}, including its settings and mods? It has no \
                 saves. This can't be undone.",
                campaign.name
            ),
            saves => format!(
                "Delete {} from {folder}, including its settings and mods? Your {saves} save(s) in \
                 data/SAVEGAME are kept, so reinstalling later picks them back up. To get rid of \
                 them too, delete that folder yourself afterwards. This can't be undone.",
                campaign.name
            ),
        }
    };
    app.confirm(
        &format!("Uninstall {}?", campaign.name),
        &message,
        "Uninstall",
        true,
        ConfirmAction::UninstallCampaign(campaign),
    );
}

/// Runs once the player confirms: moves off the campaign first if it's the active one (so
/// no autosave writes its settings back into a folder being deleted), then deletes in the
/// background.
pub(crate) fn uninstall_now(app: &mut App, campaign: &'static Campaign) {
    if app.campaign.id == campaign.id {
        let fallback = installed_campaigns(&app.paths)
            .into_iter()
            .find(|c| c.id != campaign.id)
            .or_else(|| by_id(crate::backend::campaigns::DEFAULT_ID).filter(|c| c.id != campaign.id));
        if let Some(other) = fallback {
            app.switch_campaign(other);
        }
    }
    app.campaigns_pending_update.remove(campaign.id);
    app.campaigns_busy.insert(campaign.id, "Uninstalling\u{2026}".to_string());
    app.job_stages.insert(campaign.id.to_string(), "Uninstalling\u{2026}".to_string());
    let target = *campaign;
    app.jobs.spawn(campaign.id, move |_report| {
        let paths = crate::gui::jobs::fresh_paths(target);
        JobOutcome::CampaignUninstall(target.id, campaign_files::uninstall(&paths, &target))
    });
}

pub(crate) fn on_uninstall_done(app: &mut App, id: &'static str, result: Result<UninstallResult, String>) {
    app.campaigns_busy.remove(id);
    app.job_stages.remove(id);
    app.needs_reload = true;
    let name = by_id(id).map_or(id, |c| c.name);
    match result {
        Ok(UninstallResult { kept_saves: Some(saves) }) => {
            app.show_info(&format!("{name} uninstalled"), &format!("Your saves are still in {}.", saves.display()));
        }
        Ok(UninstallResult { kept_saves: None }) => {
            app.show_info(&format!("{name} uninstalled"), &format!("{name} has been removed."));
        }
        Err(e) => {
            app.show_error("Uninstall failed", &format!("{name}: {}", crate::gui::errors::friendly(&e)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallout1_is_found_next_door_but_a_second_fallout2_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["Fallout 2", "A second Fallout 2"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("master.dat"), "").unwrap();
            std::fs::write(tmp.path().join(dir).join("fallout2.cfg"), "").unwrap();
        }
        let paths = Paths::new(tmp.path().join("Fallout 2"));
        assert_eq!(detect_fallout1_master_dat(&paths), None);

        let master_dat = tmp.path().join("Fallout 1").join("MASTER.DAT");
        std::fs::create_dir(tmp.path().join("Fallout 1")).unwrap();
        std::fs::write(&master_dat, "").unwrap();
        assert_eq!(detect_fallout1_master_dat(&paths), Some(master_dat));
    }
}
