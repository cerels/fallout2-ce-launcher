//! The search results: pages, campaigns and mods whose name (or a word a player might try for
//! them) matches, then every matching setting, editable in place.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::backend::campaigns::{CAMPAIGNS, by_id};
use crate::gui::app::{App, NavEntry, with_app};
use crate::gui::models::sync;
use crate::gui::pages::{mods, settings};
use crate::gui::{AppWindow, SearchApi, SearchHit};

/// Prefix of a hit's target when it's a campaign rather than a page.
const CAMPAIGN_TARGET: &str = "campaign:";

/// What each page is for, so "backup" finds Play and "log" finds Launcher.
fn description(entry: &NavEntry) -> &'static str {
    match entry {
        NavEntry::Play => "Campaigns, saved games, backup, export, install, update, verify, uninstall",
        NavEntry::Mods => "Load order and downloads",
        NavEntry::Rpu => "RPU: restored content, its extras and settings",
        NavEntry::Essentials => "The settings most players change",
        NavEntry::Settings(_) => "",
        NavEntry::Launcher => "Launcher settings, folders, bug report log, Steam launch options",
    }
}

fn page_hits(nav: &[NavEntry], search: &str) -> Vec<SearchHit> {
    nav.iter()
        .filter(|entry| format!("{} {}", entry.label(), description(entry)).to_lowercase().contains(search))
        .map(|entry| hit("PAGE", &entry.label(), description(entry), &entry.key()))
        .collect()
}

fn campaign_hits(search: &str) -> Vec<SearchHit> {
    CAMPAIGNS
        .iter()
        .filter(|c| c.name.to_lowercase().contains(search))
        .map(|c| hit("CAMPAIGN", c.name, "", &format!("{CAMPAIGN_TARGET}{}", c.id)))
        .collect()
}

fn hit(kind: &str, label: &str, detail: &str, target: &str) -> SearchHit {
    SearchHit { kind: kind.into(), label: label.into(), detail: detail.into(), target: target.into() }
}

pub fn refresh(app: &mut App, window: &AppWindow, search: &str) {
    let mut hits = page_hits(&app.nav, search);
    hits.extend(campaign_hits(search));
    for (name, description, page) in mods::matching(app, search) {
        hits.push(hit("MOD", &name, &description, page));
    }
    let groups = settings::matching(app, search);
    let found: usize = groups.iter().map(|(_, settings)| settings.len()).sum();
    let rows = settings::rows(app, &groups);

    let typed = app.search.trim();
    let summary = match (hits.len(), found) {
        (0, 0) => format!("Nothing matches \u{201c}{typed}\u{201d}."),
        (_, 0) => format!("No settings match \u{201c}{typed}\u{201d}, but these do."),
        (_, 1) => format!("1 setting matches \u{201c}{typed}\u{201d}."),
        (_, n) => format!("{n} settings match \u{201c}{typed}\u{201d}."),
    };
    window.global::<SearchApi>().set_summary(summary.into());
    sync(&app.models.hits, hits);
    sync(&app.models.settings, rows);
}

pub fn wire(app: &Rc<RefCell<App>>, window: &AppWindow) {
    let a = app.clone();
    window.global::<SearchApi>().on_open(move |target| {
        with_app(&a, move |app| {
            let campaign = target.strip_prefix(CAMPAIGN_TARGET).and_then(by_id);
            match campaign {
                Some(campaign) => {
                    app.navigate("play");
                    app.request_switch_campaign(campaign);
                }
                None => app.navigate(&target),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_found_by_name_and_by_what_they_do() {
        let nav = [NavEntry::Play, NavEntry::Mods, NavEntry::Settings("Audio".to_string()), NavEntry::Launcher];
        let targets = |search: &str| -> Vec<String> {
            page_hits(&nav, search).into_iter().map(|h| h.target.to_string()).collect()
        };
        assert_eq!(targets("mods"), ["mods"]);
        assert_eq!(targets("backup"), ["play"]);
        assert_eq!(targets("audio"), ["settings:Audio"]);
        assert_eq!(targets("bug report"), ["launcher"]);
        assert_eq!(targets("zzz").len(), 0);
    }

    #[test]
    fn campaigns_are_found_by_name() {
        assert_eq!(campaign_hits("sonora")[0].target, "campaign:sonora");
        assert_eq!(campaign_hits("fallout").len(), CAMPAIGNS.len());
    }
}
