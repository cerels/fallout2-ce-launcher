# The Play page is the front door: campaigns, setup steps and saves in one place

Status: accepted. Reverses the "campaign switcher stays a dropdown" choice in
[docs/terminal-ui-blueprint.md](../terminal-ui-blueprint.md), and moves the cards of
[ADR 0010](0010-campaign-cover-art.md) and the buttons of
[ADR 0016](0016-campaign-uninstall-and-verify.md) from the Campaigns page to the Play page.

A second UI/UX review found that getting into a game was spread over three places: the
Campaigns page to install, the sidebar dropdown to switch, and the Play page to pick a save,
with a launch bar repeating the picked save below it. Nothing said what was still missing before a
campaign could start, so Et Tu's Play button was lit without Fallout 1's data and the game then
failed. The settings pages had a related problem: about a hundred settings, no hint at which ones
matter, and search that filtered one page at a time.

Decision:

- **One Play page.** Campaign tiles on top, then the picked save next to the launch button, then
  the other saves. The Campaigns page and the sidebar dropdown are gone. Updating, verifying and
  uninstalling are behind "Manage…", since they're rare. The launch bar shows on every page but
  Play, which has its own button.
- **A campaign that can't be played shows its setup steps** instead of a launch button.
  `backend::readiness` decides that, for the tiles, the page, the launch bar and `--no-ui` alike:
  a campaign that isn't ready opens the window even when the player asked to skip it.
- **Any campaign can be selected**, installed or not, but only an installed one is remembered for
  the next start.
- **Essentials**, a settings page holding the settings marked `essential = true` in the core
  schemas. They're the same settings as on their own pages, not copies. A test keeps the list
  short, because a long one would be no help.
- **Search covers everything**: pages, campaigns, mods and all settings, editable in the results.
- **Closing or playing while a job runs asks first**, because every job runs inside the launcher
  and dies with it.

## Considered options

- **Keep both pages and only fix the bugs**: less work, but a new player would still have to find
  out that installing happens somewhere other than playing.
- **A first-run wizard**: shows only once, and a second code path for what the setup steps
  already show. The steps come back by themselves whenever something is missing.
- **An "advanced settings" switch** in place of Essentials: hides settings people then can't find.

## Consequences

- The badge (ADR 0008) stays, as a label on the sidebar header rather than a button.
- Switching campaigns from another page takes one more click: Play, then the tile.
- New core settings are left out of Essentials unless their schema says otherwise.
