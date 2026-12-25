//! Whether a campaign can be played right now and, if not, what's missing. The Play page's
//! setup steps, the game tiles and the launch button all ask here, so they can't disagree.

use super::campaign_files::save_slot_count;
use super::campaigns::{Campaign, DEFAULT_ID};
use super::ettu_install::{has_fallout1_data, load_ettu_state};
use super::paths::Paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// The launcher isn't inside a Fallout 2 folder: no `master.dat`/`critter.dat` beside it.
    /// Only the player can fix this one.
    NoGameFiles,
    /// The campaign (for Vanilla/CE, its engine) still has to be downloaded.
    NotInstalled,
    /// Et Tu is installed but Fallout 1's data hasn't been extracted into it.
    NeedsFallout1Data,
}

pub fn readiness(paths: &Paths, campaign: &Campaign) -> Readiness {
    if !campaign.is_installed(paths) {
        let root = campaign.root(paths);
        let has_game_files = ["master.dat", "critter.dat"].iter().all(|f| paths.ci_path(f, Some(&root)).is_file());
        if campaign.id == DEFAULT_ID && !has_game_files {
            return Readiness::NoGameFiles;
        }
        return Readiness::NotInstalled;
    }
    // An Et Tu the player set up by hand has no launcher state at all. If it has saves it has
    // been played, so it's ready. (Saves alone prove nothing: uninstalling keeps them.)
    let played_by_hand = load_ettu_state(paths).is_empty() && save_slot_count(paths, campaign) > 0;
    if campaign.id == "ettu" && !has_fallout1_data(paths) && !played_by_hand {
        return Readiness::NeedsFallout1Data;
    }
    Readiness::Ready
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::campaigns::by_id;
    use crate::backend::ettu_install::mark_fallout1_data_extracted;
    use std::path::Path;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn ce_needs_the_players_own_game_files_first_then_the_engine() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path().to_path_buf());
        let ce = by_id("ce").unwrap();
        assert_eq!(readiness(&paths, ce), Readiness::NoGameFiles);
        touch(&tmp.path().join("MASTER.DAT"));
        touch(&tmp.path().join("critter.dat"));
        assert_eq!(readiness(&paths, ce), Readiness::NotInstalled);
        touch(&tmp.path().join("fallout2-ce"));
        assert_eq!(readiness(&paths, ce), Readiness::Ready);
    }

    #[test]
    fn a_missing_total_conversion_is_simply_not_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path().to_path_buf());
        assert_eq!(readiness(&paths, by_id("nevada").unwrap()), Readiness::NotInstalled);
    }

    #[test]
    fn ettu_needs_fallout1_data_until_its_marked_extracted() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path().to_path_buf());
        let ettu = by_id("ettu").unwrap();
        touch(&tmp.path().join("Fallout1in2/fallout2-ce"));
        assert_eq!(readiness(&paths, ettu), Readiness::NeedsFallout1Data);
        mark_fallout1_data_extracted(&paths).unwrap();
        assert_eq!(readiness(&paths, ettu), Readiness::Ready);
    }

    #[test]
    fn saves_only_count_for_an_ettu_the_launcher_didnt_install() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path().to_path_buf());
        let ettu = by_id("ettu").unwrap();
        touch(&tmp.path().join("Fallout1in2/fallout2-ce"));
        touch(&tmp.path().join("Fallout1in2/data/SAVEGAME/SLOT01/SAVE.DAT"));
        assert_eq!(readiness(&paths, ettu), Readiness::Ready);
        // Reinstalled by the launcher after an uninstall that kept the saves.
        std::fs::write(tmp.path().join("Fallout1in2/.f2launcher-ettu.json"), r#"{"version":"v1"}"#).unwrap();
        assert_eq!(readiness(&paths, ettu), Readiness::NeedsFallout1Data);
    }
}
