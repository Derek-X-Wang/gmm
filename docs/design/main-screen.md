# Main screen and Settings implementation specification

## Status and authority

This specification covers the specification half of #285. It records the
accepted information architecture and both human decisions on the attention
indicator and status strip. It also records the application-shell decisions of
#326: a native menu, Settings as a modal dialog, and a bottom status bar.
On 2026-12-25 the maintainer chose the Windows desktop Gacha **B — Setup first** layout. The main-screen hierarchy below supersedes the earlier horizontal tabs and prohibition on permanent navigation for this Gacha slice.

The binding sources are:

- [#282 — wayfinder map](https://github.com/Derek-X-Wang/gmm/issues/282): purpose,
  stays/moves split, recovery rules, first-run landing, and non-goals.
- [#283 — candidate A resolution](https://github.com/Derek-X-Wang/gmm/issues/283#issuecomment-6103858665):
  **Status at a glance**, including the read-only strip, global attention
  placement, and prominent Launch action.
- [#284 — round-1 review](https://github.com/Derek-X-Wang/gmm/issues/284#issuecomment-6104009504)
  and [round-2 candidate B resolution](https://github.com/Derek-X-Wang/gmm/issues/284#issuecomment-6104674157):
  **Independent list**, full-screen Settings, separate GMM page, all six Games,
  and independent selection. Round 2 supersedes the earlier candidates. The
  map's two sections become separate pages. The subsequent Gacha Setup first
  decision replaces the main-screen sidebar prohibition.
  #326 later replaced the full-screen presentation with a modal dialog; the
  rest of round 2 stands.
- [#285 — final brief](https://github.com/Derek-X-Wang/gmm/issues/285#issuecomment-6104678223):
  the attention and status-strip requirements, Add game destination, Settings
  row state, and Library split. Human review on #285 accepted both presentation
  recommendations; those decisions are recorded under their surfaces below.
  The earlier strip brief also requires a read-only report.
- [#326 — application shell](https://github.com/Derek-X-Wang/gmm/issues/326):
  the [modal-dialog decision](https://github.com/Derek-X-Wang/gmm/issues/326#issuecomment-6133172167)
  and the [Close-only decision with the settled list](https://github.com/Derek-X-Wang/gmm/issues/326#issuecomment-6133386264).
  These revise the shell only. Settings becomes a modal dialog instead of a
  full-screen destination, global actions move to a native menu, the window
  bar's wordmark goes, and the status strip becomes a bottom status bar. #326
  states that the honesty rules, the per-Game status reporting, and the
  Settings information architecture from #282 through #285 stand. Where this
  document now departs from #284's full-screen destination, the section says so
  and names #326.

[CONTEXT.md](../../CONTEXT.md) defines the domain terms used here. ADRs
[0001](../adr/0001-gplv3-and-embed-3dmloader.md),
[0002](../adr/0002-standalone-reimplementation-not-fork.md),
[0003](../adr/0003-junctions-over-symlinks-and-copy.md),
[0004](../adr/0004-conservative-auto-update-defaults.md), and
[0005](../adr/0005-importer-origin-conduit-not-maintainer.md) remain binding.
Existing behavior cited below is a preservation requirement, not a new product
policy. No contradiction was found between the accepted layouts and these ADRs.

## Reference assets and their limits

| Asset | Accepted view | Concrete coverage |
| --- | --- | --- |
| [Main-screen prototype](https://github.com/Derek-X-Wang/gmm/blob/prototype/283-main-screen/prototype/283-main-screen.html) on `prototype/283-main-screen` | Candidate `a` | Populated and empty Library; three installed Games; Variants; one shared-hash Conflict; Mod update; inline reinstall recovery; compact expandable attention; Launch in the Game header. |
| [Settings round-2 prototype](https://github.com/Derek-X-Wang/gmm/blob/prototype/284-settings-round2/prototype/284-settings-round2.html) on `prototype/284-settings-round2` | Candidate `b` | Both arrivals; Healthy and Degraded; all six Game pages; GMM page; independent return target; readable, unreadable, missing Model Importer, and absent Game states. |

These are static references for hierarchy, spacing, grouping, and navigation
(#283, #284). Their controls do not validate paths, launch, install, move files,
or persist settings. Do not merge the HTML or use its sample versions, origins,
paths, preview notices, control header, or timestamps as application data. Its
warning styling is a reference only; the human decision on #285 governs the
attention indicator's loud shape below.

The #326 shell decisions supersede parts of both frames. In the main-screen
prototype, the window bar and the strip's position below the tabs no longer
apply. In the Settings prototype, the full-screen frame and **Back to Mods** no
longer apply. Its Games list, GMM entry, page content, and grouping still apply
inside the dialog. The shell comparison canvas used in #326 shows OK / Cancel /
Apply on board B. That point is out of date; the Close-only decision governs
(#326).

## Application shell

The maintainer chose the broad reading of #326: a redesign pass toward a native
Windows application, not a menu bar added to the current screen. This section
records what was decided. It does not change what the application reports or
how Settings is organised (#326).

### Native menu and window identity

Global actions move from in-page chrome into a native menu (#326). The global
actions in the window bar today are the Settings control and **Run setup
again**. Both become menu items. The Settings item opens the Settings dialog on
its GMM page, as the window-bar control did (arrival contract below). **Run
setup again** keeps its existing behavior: it is unavailable while a reset is
pending, and a failure stays visible as a persistent error on the main screen,
not inside the menu.

The in-page window bar's `GMM` wordmark goes. The OS title bar already carries
the application's name, so showing it twice adds nothing (#326). With the
wordmark and both global actions gone, the window bar has no content left and
is not part of the main-screen hierarchy below.

The maintainer decided the layout (#351):

| Menu | Items, in order |
| --- | --- |
| **&File** | Install ZIP game…, Settings…, separator, Exit |
| **&Help** | Check for updates…, Run setup again, Diagnostics…, separator, About GMM |

**Check for updates…** and **Diagnostics…** are routes to the panels that
already live on the Settings GMM page, not second implementations of them
(#351). **Exit** and **About GMM** are Tauri's predefined items, so the OS
performs both; About reports the running build's version from the binary's
compiled package metadata, the same single source `get_app_version` reads
(#339, #350). No literal version may be introduced for it.

**Install ZIP game…** runs Rust-owned native dialogs for the ZIP, the location
and the confirmation, then the shared create-only installation. The frontend
sends no path and receives only what to show: the new folder and the selected
EXE, or that a choice is still needed. The result is a notice on the main
screen, so the action closes an open Settings dialog first. There is no Play
for these installations yet.

Only the five GMM items reach the application. Each is forwarded from the Rust
menu handler to the frontend as an event carrying the item's id, and the
existing frontend handler for that action runs. Nothing about opening Settings
or resetting setup is reimplemented in Rust (#351).

**Run setup again** cannot grey itself out from the frontend: the item's
enabled state lives in the OS, not in a React render. The pending gate is
therefore applied where the action arrives — a click while a reset is already
running starts no second reset (#351).

The top-level labels carry `&` mnemonics so Windows underlines a letter, and
no accelerator is declared. Neither is reliable on Windows; see the limitation
row in [Open shell decisions](#open-shell-decisions).

### Native dark appearance on Windows

GMM's single dark palette also selects the native **Dark** preference at
startup (#434). The main window declares `theme: "Dark"` before its HWND and
WebView2 profile are created. After attaching the File/Help menu, startup calls
Tauri's `App::set_theme(Some(Theme::Dark))` so muda's menu bar receives the same
preference before the hidden window is shown. No stylesheet or palette guard
changes are involved.

This is a **startup-applied fixed preference**, rather than live OS-theme
following: controlled surfaces do not need to read the Windows theme. It keeps
the frame, menu bar and WebView2 context menu dark under Windows Light as well
as Dark, without adding an OS theme-change handler.

Two stock Windows surfaces remain OS-controlled with the pinned APIs: the
**File dropdown** and the **Select Folder dialog**. muda 0.19.2's theme control
paints the menu bar; its stock popup still follows Windows. The common-dialog
backend in rfd 0.16.0 exposes no theme option, and a dark owner does not force
its picker dark under Windows Light. These are explicit limitations of this
implementation. No undocumented process-wide dark-mode hooks or replacement
dialogs are introduced. When checking those two surfaces after changing the
Windows mode, relaunch GMM; live following is not promised.

The [Windows evidence for #434](../evidence/434/README.md) records each
surface's before/after result, Dark-mode recheck, verification method and
remaining unverified cases.

### Settings as a modal dialog

Settings opens as a **modal dialog** over the main screen (#326). The
maintainer chose it over the full-screen destination, a separate window, and a
docked panel. It is drawn inside the main window, not as a separate OS window.
It opens from the menu's Settings item. The existing status-bar Settings link
and Add game also open it, on a Game page (arrival contract below). While it is
open, the main screen stays in place behind it and does not accept input.
Closing the dialog shows the main screen exactly as it was left.

This replaces the full-screen destination of #284 round 2. That round chose a
full screen so Settings would not show Launch or the Mod list while the user
configures. The dialog keeps that rule for its own content: it contains no
Launch control and no Mod list. Everything else from #284 round 2 stands
inside the dialog: the list of all six Games, the separate GMM entry, one page
at a time, and a Game selection independent of the main screen.

The dialog dismisses with **Close only**. It has no OK, Cancel, or Apply
(#326). Settings changes continue to commit as they do today: each editor
commits its own change through its own mutation. The dialog is a container,
not a transaction. Nothing in it may claim a reversal the code cannot perform.

The reason is architectural. A toggle changed inside the dialog is already
saved before the user reaches any button. A Cancel would therefore have to
abandon changes that are already committed, which the code cannot do. A Cancel
that does not cancel is the same defect as the controls and messages this
repository has removed for claiming more than they establish. Windows 11's own
Settings also applies changes at once and has no OK or Cancel (#326).

Transactional settings editing is not rejected; it is a separate decision that
#326 did not take. If buffered edits with a real Cancel are wanted later, that
decision must account for the controls that are operations rather than
settings, such as Re-detect, Install, and Browse. Those cannot be buffered
(#326).

**How the main screen behind it is held out of reach.** Until #353 Settings was
a destination that unmounted the main screen, so nothing behind it could be
clicked or focused and no containment had to be written. The dialog leaves the
screen mounted, so the containment is now explicit and has three parts, all
required (#353):

- The main screen and the status bar carry `inert` while the dialog is open.
  That is the browser's own containment — no pointer events, no focus, no place
  in the accessibility tree — and WebView2 has honoured it since Chromium 102.
  `App.css` states the pointer half of the same rule as `[inert] {
  pointer-events: none }`, so the refusal is in the cascade as well as in the
  engine and is observable without a layout engine.
- They also carry `aria-hidden`, and the dialog carries `role="dialog"` and
  `aria-modal="true"`. Together these leave the dialog as the only surface
  assistive technology can reach, including on any runtime that does not
  implement `inert`.
- The dialog owns a focus cycle of its own: Tab and Shift+Tab move between its
  own tab stops and wrap, and a Tab pressed while focus sits outside the dialog
  pulls focus back into it. This is the dialog's own guarantee rather than a
  property of the window around it, so one missing attribute on the window
  chrome cannot let Tab walk into the screen behind. The cycle skips the
  retained `hidden` Settings pages, which is the same property
  `LibraryPathEditors.test.tsx` already holds for those pages. Because the
  cycle intercepts every Tab press, it also has to reproduce what the browser
  would have done inside a radio group: a group is **one** stop, entered at the
  checked radio or at the first radio when none is checked, with the arrow keys
  — which the handler never sees — still moving inside it (#360).

A native `<dialog>` with `showModal()` would supply the first and third parts
itself. It was rejected because the surface's `hidden` attribute is what
retires it between visits and keeps the retained pages' drafts alive (#309,
#344), `showModal()` cannot be called on a hidden element, and jsdom
implements neither — the retention guards would have had to be rewritten
around an untestable mechanism (#353).

Opening the dialog scrolls nothing. The main screen stays where the user left
it and the dialog scrolls inside itself, so there is no entry scroll position
to take and nothing to put back in the ordinary case. The return still
restores the anchored Mod row, because the main screen can reflow while the
dialog is open — a notice above the Mod list appears or clears — and the
anchor is how the user's place survives that (#353; see
[Arrival and return contract](#arrival-and-return-contract)).

### Status bar

The per-Game status strip's content moves to a **status bar at the bottom of
the window** (#326). It still reports the Game and the Model Importer as
separately labelled facts, as #324 also requires. Its payload, wording, path
states, read-only rule, and Settings link are unchanged; see
[Per-Game status bar](#per-game-status-bar).

The bar is a `<footer>` outside `<main>`, so it carries the `contentinfo`
landmark and is not one of the main-screen slots above. It is **fixed to the
viewport**, and `.app`'s bottom padding is its scroll clearance (#352). The
alternative — a height chain on a wrapper above `.app` — was rejected because
it has to move the scrolling element from the window into `.app`, while the
Settings return reads `window.scrollY` and calls `window.scrollTo` to restore
the scroll position and the anchored Mod row. The bar keeps a bounded
`max-height` with its own scroll so a long wrapped status cannot grow over the
page at the 900x600 minimum window size (#351), and the clearance is held at
or above that height. The strip's summary remains the only live region in the
bar; the bar itself announces nothing (#352).

The bar **stays on screen while the Settings dialog is open**, inert with the
main screen (#353). #352 rendered it only when no Settings page was open,
which was right while Settings replaced the whole screen. Under the dialog the
main screen stays visible behind, so a bar that disappeared would change the
shape of the window behind the dialog and pop back on Close, and `.app`'s
bottom padding — the bar's scroll clearance — would be left holding a gap with
nothing in it. Unmounting it would also take the `data-settings-arrival`
marker that the focus return resolves after Close. Because it is visible, it
is inert: a visible bar may not be a live second route into Settings while
Settings is already open.

The bar also carries **one reading about GMM's own update** (#357). An
available update is a fact that stays true until someone acts on it, which is
what this bar is for, so it is stated here rather than in a card floating in
the corner. The card that used to float there is removed, not relocated: it
covered the bar's own Settings link, it drew undimmed over the modal Settings
dialog because it was rendered outside the scrim, and it stayed
mouse-clickable while the screen behind the dialog was inert even though the
dialog's focus cycle made it keyboard-unreachable. A reading occupies space
instead of floating, so it covers nothing and is inert with the bar it is in.

The reading sits after the Game and Model Importer facts, whose decided
payload and wording do not move to make room (#285, #324, #348). It states an
offer with its version, a download in flight, an installed build waiting for a
restart, a failed check, and a failed installation. It says nothing when the
check is idle, running, or found the build current, and nothing after a
decline: that question has been answered, and Settings keeps the declined
outcome. Its only control is a route to the **GMM updates** group on the
Settings GMM page — the same destination as Help → **Check for updates…**
(#351). The decision to install stays there behind that group's own explicit
click, and declining, remembering a decline and re-offering are unchanged
(#346, ADR 0004). The reading adds a row to the bar, so it is the bar's
`max-height` and its own scroll that keep a long Game status beside it from
growing the bar over the page (#351, #352).

### The docked panel goes to the selected Mod

The docked panel was a candidate for Settings in #326 and lost to the modal
dialog. It is not discarded. It is reassigned to the selected Mod's detail in
[#327](https://github.com/Derek-X-Wang/gmm/issues/327). The split is the
ordinary desktop one: a dialog configures the application; a panel follows the
selection (#326). #327 specifies a dismissible, selection-driven inspector beside
an otherwise live Mod list. It carries no navigation and occupies no space by
default. Selecting a Mod opens it; closing it returns focus to the selected row.
An opened inspector with no selected Mod states that explicitly. Its read-only
detail uses the Library-audit definition-list convention. No row controls move
or acquire copies here; those moves belong to #418.

The Gacha Setup first decision allows permanent Library and Game navigation.
The Mod inspector remains selection-driven and dismissible. Its requested docked
width is remembered in `settings` under `mods.panelWidthCssPx`, in CSS pixels,
independently of native window geometry. At the 1100x760 default, the list keeps
at least 400 CSS pixels and the inspector stays beside it, sticky while the list
scrolls. At the 900x600 minimum, a readable non-modal drawer occupies the lower
part of the navigation columns, with the Game selector independently scrollable
above it. The drawer leaves the full-width Mod list and all its row controls
reachable. Its width follows the available space without changing the remembered
docked width. The drawer and docked panel scroll internally below the native
menu and above the status bar. F6 from a Mod row moves focus to the inspector,
and Escape or Close returns focus to the selected row. The inspector does not
take layout space when closed. Do not reopen the Settings presentation to
reclaim this panel.

### Open shell decisions

The maintainer has **not** decided the remaining open items below. They are recorded here so
that no ticket treats them as settled. Items marked *needed for coherence* were
not raised as open in #326, but this document cannot specify them without a
decision. Resolved items are retained here as **DECIDED**.

| Item | What is known | Source |
| --- | --- | --- |
| Window default and minimum size — **DECIDED** | The window opens at 1100x760 and refuses to shrink below 900x600. The default has to fit the Settings dialog with the main screen still visible behind it; at the former 800x600 the dialog filled the window and stopped reading as a dialog. | #351 |
| Remembered window size and position — **DECIDED** | The window remembers its size, its position and whether it was maximised, and reopens that way. Windows applications do, and a window that reopens at the factory size every time reads as a web page that happens to have a frame. The state is one `settings` row, `window.mainGeometry`, holding physical pixels — the same SQLite table every other preference lives in, not a second mechanism. **One display, one DPI, one rectangle.** The display the window would primarily occupy is resolved first by greatest overlap, the rule Windows itself uses to assign a window's DPI and to pick a maximise target, and that one display's scale factor then governs everything: the 900x600 minimum clamp (measured in *its* logical pixels, because a 1400x900 window saved at 1x is 700x450 logical on a 2x screen), the reachability thresholds, and the maximised containment. Judging each candidate display on its own terms is wrong — a high-DPI neighbour vouches for a title bar the window does not have. **Restore only when the result is reachable**: at least 120 x 20 logical pixels of the window's title-bar strip (its top 32 logical pixels) must land on that display, judged on the rect that will exist *after* the clamp, and the plan is **physical pixels applied unconverted** so the checked rect and the applied rect are the same four integers. The minimum is clamped here rather than left to the backend, which does not enforce it for a programmatic size. Geometry that fails the rule, geometry that will not parse, and a first run all take the same path — open at 1100x760 and say nothing. A maximised window maximises onto that display but restores *down* to the default, placed wholly inside it first; the pre-maximise size is deliberately not remembered. Written once the window has been still for 500 ms — a debounce every move resets, never a write on close, so close has nothing to flush and cannot be delayed by one. **No user-facing control**: nothing in Settings, no reset, no message when the fallback happens. DPI assignment, minimum-size enforcement and maximise display choice are reasoned from Microsoft's contract and tao's source, not observed; #326 collects the Windows evidence. | #369 |
| Keyboard access and accelerators | Standard Windows shortcuts and keyboard-only paths to each surface. The existing Escape return from Settings is preserved (arrival contract below); nothing else is decided. Menu accelerators are blocked by the limitation row below, not open for decision. | #326 |
| Per-flow evidence from the Windows playbook | #326 carries a read-only evidence playbook for a Windows session. Its results inform the two items above. | #326 |
| Menu structure — **DECIDED** | **&File** { Install ZIP game…, Settings…, separator, Exit } and **&Help** { Check for updates…, Run setup again, Diagnostics…, separator, About GMM }. **Check for updates** and Diagnostics are menu routes to their existing homes on the Settings GMM page, not new surfaces; Exit and About GMM are predefined items. See [Native menu and window identity](#native-menu-and-window-identity). | #351 |
| Menu keyboard accelerators and Alt mnemonics on Windows — **KNOWN LIMITATION, not an oversight** | Neither works reliably: WebView2 receives the key press before the host window does, so the menu never sees it ([tauri-apps/wry#451](https://github.com/tauri-apps/wry/issues/451), open; [tauri-apps/tauri#4085](https://github.com/tauri-apps/tauri/issues/4085)). Clicking works. The labels keep `&` mnemonics so Windows underlines a letter if a future runtime delivers the key, no accelerator is declared, and no JavaScript keyboard workaround exists — a declared shortcut would label behaviour that does not happen. Do not reopen this as a bug against the menu; it is upstream. | #351 |
| Dialog size and behavior in a small window — **DECIDED** | The dialog is bounded by the window, not given a fixed size: at most 1120px wide and as tall as the window allows, inset 2rem from every edge, which is 836x536 at the 900x600 minimum (#351) and settles at the 1120px content width from 1100x760 up. The panel scrolls inside itself, so a long Settings page never pushes it past the window edge. It is **not resizable**: a resize handle would add window-management state that #326 left undecided, and there is nothing for it to reveal — the dialog shows one page at a time and its two-column layout already reflows at 600px. | #353 |
| Status bar presentation of long content — **DECIDED** | For missing required Game entries, the bar shows a warning sign and **Missing Game entries**, without the missing paths. The requirement to carry the list in the bar is withdrawn. No fact disappears without a route to it: the bar's Settings link opens that Game's page, where the missing paths remain visible. | #348 |
| Windows 11 look: fill the window and adopt the published proportions — **DECIDED** | The window no longer centres a column. `.app` and `.onboarding` fill it and align left on a 1.5rem inline gutter, the status bar's inline padding is that same gutter instead of a gutter computed from a page width, and the line-length cap moved onto paragraph text (Microsoft caps the line, not the page). The control vocabulary moved onto Microsoft's published metrics: three corner radii (8px containers, 4px in-page elements, 2px under 32px), the Windows 11 type ramp with nothing below 12px, Segoe UI Variable named ahead of Segoe UI with nothing bundled, and a neutral 32px button with a 1px contour so the accent fill belongs to Launch alone. Nothing the application says or does changed. **A Fluent component library is rejected**: it covers the control vocabulary only, at the cost of every surface and of handing the dialog's three mutation-proved guarantees to a third party's focus manager, and its own `fontFamilyBase` is `'Segoe UI'`, so it does not even deliver the font. **Mica and Acrylic are deferred, not rejected**: they decorate a layout rather than fix one and need a transparent window, which fights the native decorations #326 gained. Reconsidered only after Windows screenshots of this result. The 2026-12-25 Gacha Setup first decision replaces the no-sidebar rule with stable Library and Game panes; the selection-driven inspector in #327 stays within the Game context. Specified in `docs/research/windows-native-look.md` §6.2, bounded by §6.3. | #365, #366, #367 |
| Mod inspector — **DECIDED** | #327 adds a dismissible, selection-driven inspector within the live Mod workspace, with no navigation and no space occupied by default. The Setup first shell preserves this behavior. See [The docked panel goes to the selected Mod](#the-docked-panel-goes-to-the-selected-mod). | #327, reconciles #282 and #283 |
| An available GMM update in the window — **DECIDED** | An available update is a **reading in the bottom status bar**, after the Game and Model Importer facts, routing to the **GMM updates** group on the Settings GMM page. The fixed-position startup notice is removed, not relocated: it covered the bar's Settings link, drew undimmed over the modal Settings dialog, and stayed mouse-clickable while the screen behind the dialog was inert although the dialog's focus cycle made it keyboard-unreachable. The bar reads an offer, a download in flight, an installed build awaiting restart, a failed check and a failed installation, and says nothing when idle, checking, current, or after a decline. It is **not a second notification system and not a new consent surface**: Install update, Skip this build and Restart to apply stay in Settings behind their own explicit click, and declining, remembering a decline and re-offering are unchanged (#346, ADR 0004). The reading adds a row, so the bar's `max-height` and its own scroll keep it from growing over the page. | #357 |

A visual pass (how the application looks, as opposed to how native it feels)
is a separate axis and is not part of #326 (#326).

## Main-screen information architecture

The main screen manages the current setup, saved presets, Library and Launch
for one Game. The maintainer's 2026-12-25 Gacha B decision supersedes the
horizontal Game tabs and Mods-first ordering from #282 and #283. The native
menu, window identity, Settings dialog and status bar from #326 remain.

The window has three columns:

1. Stable Library navigation, with Gacha as the supported category.
2. A vertical Game selector showing Games with saved paths or unverified path
   reads, plus Add game for remaining supported Games. Up/Down and Home/End
   select adjacent or boundary Games. Settings selection stays independent.
3. The selected Game context. Its header contains the Game name and primary
   Launch action. Global attention and Game Session context and conditional
   warnings retain their existing scope. Current setup and Saved presets
   appear before the Mod list, followed by Mod updates. Preset application
   remains explicit; selecting a Game or viewing a preset changes no Mods.
   The current setup reports recorded Mod choices, with uncertainty for
   recovery or unavailable readings.

The Game selector and header share the same identity treatment. Use a verified
title image from known Game metadata or a known local resource location if
available through a safe image reader, then a verified Game icon, then initials.
The current registry supplies only the Game code and display name, so this
slice renders initials. No directory scanning or remote artwork requests.

The fixed bottom status bar follows the selected Game only; delayed reads for
other Games must never replace its content. Global GMM updates and Game
Session operation gates retain their scope. Conflict counts describe observed
shared resource hashes, with impact/action guidance and collapsed evidence.
An omitted or unavailable scan leaves the full impact unknown.

Conditional notices must not bring the configuration panels back above the Mod
list (#282). A per-Mod recovery warning stays on that Mod's row. A Game-level
Model Importer recovery summary can point to its Settings page; its full
configuration and recovery controls belong with `ImporterPanel` in Settings.
Existing `StartupReconcileNotice`, interrupted-launch notices, and skipped-setup
resume controls remain available (#282). A healthy completed startup needs no
recovery card. A reconcile failure names the affected Game and the error and
must not claim its Junctions were repaired, nor that the Game was left
unchanged: the pass commits per Mod, so links checked before the error may
have been repaired. The notice keeps four outcomes apart: still checking,
skipped because a Game Session was running (nothing checked or changed),
failed before reaching every Game, and completed. A completed pass names each
Game and Mod whose link it left alone because it points somewhere other than
the Mod's Library folder; it never replaces such a link. Only a completed pass
with no failures and no such links is silent; a finished reply that does not
say which outcome it is says the check could not be confirmed.

### Per-Game status bar

#283 introduced this report as a thin status strip below the Game tabs. #326
moves its content to a status bar at the bottom of the window. Only its
position changes; the payload, wording, and path-state rules below stand.

The read-only status bar links to that Game's Settings page (#283), which
opens in the Settings dialog. The human decisions on #285 and #324 set its
payload: **`Game and Model Importer (<Importer>)`**, with a labelled Game fact,
Model Importer name and the Model Importer state the check established, the
saved Game path, the verified installed version, and a compact pin marker when
an Importer Pin applies. That state is one of three: required entries present
(`installed`), required entries not found (`requiredEntriesNotFound`), or not
verified (`unverified`). A wrong-type entry is `unverified` and carries its
layout error. No state is a fault label. A Model Importer that was never
installed is the normal state before installation, not a broken one (#340).
The data cannot yet tell an absent Model Importer from a damaged one; see
[Known data limitation](#known-data-limitation). Importer Origin detail stays
in Settings and does not appear in the status bar. The status bar contains no path editor,
Install/Update, rollback, Importer Pin control, Origin editor, or Library
mutation control.

When the path is unreadable, the line leads with **Game: Cannot tell — install path
unreadable**, preserving the Game scope label used for every status-bar state.
Keep the saved path, report Model Importer state as unverified,
never say “not installed,” and never infer a version. When the Game is readable
but its Model Importer is confirmed absent, keep the status bar visible with
**Model Importer not installed** and its Settings link. That link is the route
to fixing this state (#285 human decision).

A saved Game directory confirmed missing has its own wording: **Game: Saved
installation cannot be found**, identifying the missing directory and retaining
the saved path and Settings link. An existing saved directory with missing
required Game entries instead says **Game: Required Game files or directories
not found**, with a warning sign and **Missing Game entries**. The bar does not
list the missing paths; its Settings link opens that Game's page, where the
paths remain visible (#348, refining #324).
Both report Model Importer state as unverified. Do not reuse “no saved path” or
“Model Importer not installed.”
All status-bar states follow the filesystem and path-state contract below; only
verified installed facts may supply an installed version (#285 human decision).

### Known data limitation

This is **not** a decided behavior. It is recorded here so that no ticket
treats the current wording as proof of a distinction the data does not make.

| Open item | What is known | Source |
| --- | --- | --- |
| Absent versus damaged Model Importer | A Model Importer that was never installed and an installed one that has lost required entries both report `requiredEntriesNotFound`. Nothing downstream can tell them apart, so both get the absent wording. A damaged install cannot be reported until the data separates the two. Do not add a fault label to `requiredEntriesNotFound` in the meantime. | [#341](https://github.com/Derek-X-Wang/gmm/issues/341) |

### Surface ownership

| Surface | Destination and scope | Source |
| --- | --- | --- |
| `ModList`, Variants, Conflicts, per-Mod recovery | Main, selected Game; preserve the existing list internals. | #282, #283 |
| `SessionBanner`, `LaunchGameButton` | Main; session facts remain cross-Game, Launch names the selected Game. | #282, #283 |
| `ModUpdatesPanel`, Mod update badges | Main; retain the existing weekly-check preference and explicit apply behavior. | #282, ADR 0004 |
| `AttentionView` | Compact expandable indicator in the main global header line; all Games, not just visible tabs. | #282, #283 |
| `Settings` install-path editor, `RebuildJunctions` | Selected Game's Settings page. | #282, #284 |
| `ImporterPanel`, `ImporterOriginPanel` | Selected Game's Settings page, including Origin Proposals and Origin Dismissals. | #282, #284, ADR 0005 |
| `LibraryPathsPanel` | Global root on GMM; one override on each Game page. | #284 round 2 |
| All-Games importer-recommendations switch | GMM page, with a named link from each Game's Importer Origin group. | #284 candidate B, ADR 0005 |
| `NetworkPanel`, `UpdatesPanel`, `Diagnostics` | GMM page. | #282, #284 |
| `LibraryAuditWarning` | Conditional recovery surface on its Game; retain its existing attachment to the Game install-path group when that group moves to Settings. | #282 recovery preservation, #284 |
| `WindowBar` (Settings control, **Run setup again**, `GMM` wordmark) | Removed from the page. Settings and **Run setup again** are native menu items; the wordmark is dropped. Done in #351. | #326, #351 |
| `GameStatusStrip` | Status bar at the bottom of the window, selected Game; payload and wording unchanged. | #283, #285, #324, #326 |
| `StartupUpdateNotice` | Removed from the page. An available GMM update is a reading in the status bar, routing to `UpdatesPanel` on the GMM page, which keeps every consent action. Done in #357. | #346, #357, ADR 0004 |
| `SettingsDestination` | Modal Settings dialog over the main screen, dismissed with Close only. | #284 round 2, #326 |

### Main-surface states

Moving these surfaces preserves their existing operation states (#282, #285).
They can coexist: a populated Library can have a Conflict, an unavailable Mod,
an update-check error, and an active Game Session at the same time.

| Surface | States and required result |
| --- | --- |
| Selected Game/inventory | Registry/path reads pending, available, or failed; zero configured paths; one or more configured paths; selected Game changes. Show read failures as unavailable, with Settings reachable. Never render an absent Game as an installed tab. |
| Status bar | Checking, verified Game/Model Importer facts, or unavailable check, plus the four path cases below and distinct reports for a missing saved Game directory and missing required Game entries. Keep read-only and preserve the decided payload and wording above; the status bar stays visible when a readable Game has no Model Importer (#285 human decision). A GMM update adds one reading after those facts, with a route to the GMM page and no consent control of its own; it is absent unless there is an offer, a download, an installed build awaiting restart, a failed check or a failed installation (#357). |
| Launch | Ready action, launching, active Game Session, returned session, or rejected launch. Preserve `launch_game` and its existing AV-pattern guidance via `av_guidance`; keep other command failures visible near Launch. Pending/session locks do not remove the primary action's identity. |
| Game Session context | Reading/unavailable, no active session, active session, cleaned stale session, or interrupted launch reservation. Continue existing session-event refresh while the Settings dialog is open, so closing it does not fabricate an ended session. |
| Mods/Variants | Mod query pending/error, confirmed empty, or populated; existing enabled/disabled choices; Variants absent, loading/error, or available; Variant change pending/success/failure; recovery quarantine. Retain existing controls and their individual gates. |
| Conflicts | Checking/error, verified none, or verified conflicts. A failed check is not a no-Conflict result. Preserve existing row disclosures; do not choose a winner. |
| Mod updates | Global weekly preference loading/error or enabled/disabled; Game check pending/error or successful with no updates/available updates; row update checking preference; apply pending/success/failure. A failed check is not “current,” and failed apply feedback survives a disappearing badge. |
| Setup/reconcile notices | Setup completed or skipped; resume/reset pending/rejected; startup reconciliation pending/finished with per-Game failures. Successful completion may remove a notice; an operation error still needs stable feedback. |

## Game navigation and independent Settings context

Settings opens as a modal dialog over the main screen (#326). The dialog
contains no Launch control or Mod list (#284 round 2). The main screen stays
behind it, unchanged and not accepting input, until the dialog closes (#326).
Keep the Settings title and the **Close** action in the dialog. Down its left
side, list every supported Game under Games. Each row has the Game name and one
line of state. Put **GMM settings** below that list under its own Application
heading. Show one selected page at a time (#284 candidate B).

#284 round 2 made Settings a full-screen destination that replaced the main
screen completely, with a **Back to Mods** action and no main-screen backdrop.
Its purpose was to keep Launch and the Mod list out of Settings. #326 replaces
that presentation with the dialog. The dialog's own content still excludes
both, and the main screen behind it cannot be used until the dialog closes.

All six titles are reachable: Genshin Impact (`gimi`), Honkai: Star Rail (`srmi`),
Zenless Zone Zero (`zzmi`), Wuthering Waves (`wwmi`), Honkai Impact 3rd (`himi`),
and Arknights Endfield (`efmi`). Use the existing supported-Game registry and
display names; an absent Game's row remains selectable (#284). The sidebar is
inside Settings only. It is not shared permanent chrome (#282, #284).

### Arrival and return contract

| Action | Destination | Effect on main-screen selection |
| --- | --- | --- |
| Status-bar Settings link for Game X | Settings dialog, Game X page. | None. |
| Status-bar GMM update reading's route | Settings dialog, GMM page, where the **GMM updates** group already lives. | None; the reading is about GMM, not about a Game (#357). |
| Menu Settings item | Settings dialog, GMM page. | None; global arrival implies no selected Game page. |
| Menu **Check for updates…** or Diagnostics… item | Settings dialog, GMM page, where both panels already live. | None; same global arrival as the Settings item. |
| Add game, then choose Game X | Settings dialog, Game X page, with its install-path editor reachable. | None; do not create a main-screen tab by selecting it. |
| Select a Game row in Settings | That Game's Settings page. | None, for either arrival route. |
| Select GMM settings or a named scope link | The named Settings page. | None. |
| Close, or the existing Escape return | Dialog closes; main shows the Game left on entry. | Restore that selection and the user's place in its Mod list. |

Return also restores keyboard focus to the control the visit was opened from.
A menu-opened visit has no such control in the page, so the global arrival
falls back, in order, to the selected Game tab, then Add game when no Game is
installed yet, then the main region itself. Focus may not be left on `<body>`:
the next Tab press would restart from the top of the window (#351).

The first two routes are binding (#284 round 2). #326 moves the global entry
point from the window bar to the menu and keeps its GMM-page arrival. Add game
is the existing setup affordance routed to the now-decided destination (#285),
which now opens in the dialog (#326). Retain its supported-Game chooser rather
than silently choosing a Game. Do not adopt
candidate A's shared selection or candidate C's route-dependent policy (#284).
Navigation within Settings can change its own page and Game selection only.
Its header and form labels name the Game being configured. Candidate B's Back
action named the main-screen return Game. The dialog's action is **Close**
(#326), and the return Game stays visible behind the dialog.

### Installed-only tabs and adding a Game

The asymmetry is deliberate: main lists installed Games; Settings lists all six
(#284). For navigation, preserve the existing installed-tab definition: a
successfully read, non-empty saved Game install path. This is configured
membership, not a fresh assertion that the filesystem is healthy. A saved path
that is unreadable or now missing retains its Game's tab and repair route.
Neither failure nor a missing Model Importer removes that tab (#284 prototype
and #285 uncertainty requirement).

Setting a valid install path is how an absent Game gains a main-screen tab
(#284). The change refreshes tab membership after the backend accepts it; a
failed save does not add a tab. Adding a Game while in Settings does not select
it on main. Closing the dialog still returns to the prior Game. If no Game was
selected because there were no configured paths, use the existing
first-installed-Game fallback after paths load; this is initialization, not
shared Settings selection.

While saved paths load, report that the inventory is being checked. If one read
fails, name the affected Game and retain any last known configured membership;
do not label it absent or show a successful zero-installed-Games answer. Keep
known tabs usable and keep global Settings available for every Game. With all
reads successful and no saved paths, show the no-Game setup landing and Add game,
not an invented installed Game (#282, #284; existing `GameTabs` behavior).

## Filesystem and path-state contract

These are the prototype's four named states, not four interchangeable messages
(#284 candidate B; #285). The brief's three-way distinction refers to the three
non-healthy cases. Keep both Game state and Model Importer state in the data used
to render them.

| Prototype state | Evidence | Settings Game-row line | Game page behavior | Main tab |
| --- | --- | --- | --- | --- |
| `healthy` | Game path is readable and Model Importer presence is verified. | `<Importer> installed · Game readable` | Show saved path and verified installed facts; show existing configuration controls. | Present. |
| `unreadable` | A saved path cannot be checked: permission error, sharing violation, I/O failure, unavailable storage, or other uncertainty. | `Cannot tell · path unreadable; Model Importer unverified` | Keep the saved path. Say the Game and Model Importer cannot be verified. Show the actual failure and path-repair route; infer no installed version. | Retained. |
| `missing` | Game executable/path is readable; Model Importer files are confirmed absent. | `Game readable · Model Importer not installed` | Retain the Game path; offer the existing explicit install action. No installed version or pin-to-current is inferred. | Present. |
| `absent` | No saved install path. The prototype also has no detected path. | `Absent · no saved path` | Show the empty path editor and detection/picker routes. A readable Game path is needed before Model Importer installation. | Absent. |

“No saved path” is a fact about configuration, not proof that the Game exists
nowhere on disk. Auto-detection failure does not strengthen it into that claim.
Similarly, a recorded Importer Origin or version alone is not proof of readable
Model Importer files (#284, #285; ADR 0005).

Only an explicit `NotFound` proves filesystem absence. Report two distinct Game
path states (#324): `savedPathNotFound` means the **saved Game directory
itself** is confirmed absent; `requiredEntriesNotFound` means that directory
exists but required Game files or directories are confirmed missing. Recheck the
saved directory before reporting missing required entries; if it vanished,
report the missing saved directory; if it is now the wrong type, report `invalid`
instead of missing required entries. Keep a failed recheck as uncertainty.
Retain the saved path and configured tab in both states, identify the missing
paths, and keep the Model Importer unverified. Only the first state says the
saved installation cannot be found. Settings must name the Game in that claim,
including beneath a Model Importer heading: **Saved Game installation cannot be
found**. In Settings, both the Game path details and the Model Importer panel
label the list **Missing Game entries:**. The status bar uses a warning sign
and **Missing Game entries**, with the list available through its Settings link
(#348). Do not call either state prototype `missing`: that state means a
readable Game with no Model Importer. Do not erase the setting or relabel it
`absent`. If Model Importer inspection fails while the Game is readable, keep
the verified Game fact and report Model Importer state as unverified; it is not
the `missing` case (#284, #285; repository filesystem-uncertainty rule).

Apply the same discipline to Library paths, Junctions, backups, recovery
directories, and status queries. Loading is not absence. A failed read is not
an empty list, healthy status, completed cleanup, or “up to date.” A previous
successful result may be retained only as a clearly identified previous result
while a new check is pending or failed. Never replace current uncertainty with
a plausible version or default path (#282 recovery rules; #285).

## Settings pages and their states

Use candidate B's content grouping (#284): Game path first, Model Importer and
Importer Origin groups next, then the Game's Library path. On GMM, put the
global Library root first, then Network, GMM updates, importer recommendations,
and Diagnostics. The reference uses full-width path groups and paired smaller
cards when space permits; a narrow dialog wraps the forms while retaining the
left navigation. The modal dialog is the only Settings shape (#326); do not
introduce another. The dialog's size relative to the window is an
[open shell decision](#open-shell-decisions).

### Per-Game page

| Group | Required content and controls | States to preserve |
| --- | --- | --- |
| Game install path | Named Game, path-state explanation, `PathField`, Apply/Enter, folder picker, Auto-detect/Re-detect; `RebuildJunctions` and its result. | Initial read pending/error; no saved path; saved/manual or detected path; draft; picker cancelled; save/detect pending; accepted or rejected save; detection finds a path or returns none; rebuild pending, success, or partial/failure report. Path checks follow the preceding table. |
| Model Importer | Verified installed facts, latest-release/update information, existing install/apply-update, rollback and Importer Pin controls; `LoaderVersionNote`; full importer recovery warning. | Checking; installed; confirmed absent; filesystem unverified; release/update check failed; available update; pinned/unpinned; install/rollback/pin pending and outcome; no backup to roll back to; pending recovery, described below. A failed upstream check is not “current.” |
| Importer Origin | Origin in effect and precedence layer; installed origin versus future install target; inline Origin Proposal, reason and replacement disclosure; decline/undo; override editor and clear action. Named link to GMM recommendations. | `ImporterOriginStatus` loading/error; `inEffect`/`noneInEffect`; installed `known`/`unknown`/`unreadable`; override `notSet`/`set`/`unreadable`; proposal absent/present; dismissals empty/present/unreadable; recommendation-list unusable; each action pending/success/failure. Keep each existing error rather than hiding it behind an absent proposal. |
| Library for this Game | Effective path, whether inherited or overridden, existing path editor/picker, Reset override, and `View global Library root` link. Retain overlap/move/Junction-restore reports in the affected scope. | Resolving/error; inherited or overridden; dirty draft; move/reset pending; accepted move; refused move; overlap repaired by setting-only change; partial Junction restoration. No override means Reset is unavailable, not that the Library is absent. |
| Conditional Library audit | Existing `LibraryAuditWarning` and its inspection, recover/name, delete confirmation, and duplicate-ownership review flows. | No findings; unreferenced folders; duplicate records; blocked duplicate choice; confirmation open/cancelled; action pending; recovered/deleted/resolved; rejection or partial filesystem result. Audit unavailable is not a clean audit. |

This relocates existing surfaces without changing their semantics (#282, #284).
In particular, Importer Pin suppresses version prompts only; it does not suppress
Origin Proposals. Unknown installed origin is not “not installed” and is not a
new proactive warning. Update stays on the installed origin. An explicit origin
change invalidates the install and clears its pin. A proposal makes the
replacement explicit; dismissals remain reversible on this Game's page
(ADR 0005). A future-install origin must never stand in for installed evidence.

### GMM page and Library scope split

| Group | Required content and controls | States to preserve |
| --- | --- | --- |
| Global Library root | Effective/default root and global override; existing editor/picker and Reset to default. Named links to per-Game Library pages. | Resolving/error; default/override; draft; moving/resetting; successful move; refused move; overlap-setting repair; per-Mod Junction restoration failures. |
| Network | Existing proxy URL, optional username/password, Save, Test connection. | Configuration loading/error; unset/set; edits; save/test pending; success/failure. Saved password is not exposed; retain the existing successful-save draft clearing and diagnostics redaction. |
| GMM updates | Existing signed update check, progress and Restart to apply action. | Existing `UpdateState`: `idle`, `checking`, `up-to-date`, `available`, `downloading`, `installed`, `error`. Show download progress if known; error is not “latest.” |
| Importer recommendations | The all-Games preference and its explanation; links to Game-specific proposals/dismissals/overrides. | Loading/error, enabled/disabled, preference mutation pending/success/failure. Turning off removes the recommendation layer, not just prompts; it preserves dismissals. |
| Diagnostics | Read-only log directory and existing local export action. | Log directory loading/error/available; export dialog cancelled; exporting; exported artifact result; export failure. No background upload or editable log path. |

The global Library root is edited only here; each per-Game override is edited
only on its Game's page (#284 round 2). The Game page states whether it follows
the root and links to it. The GMM page names the scope of inherited changes and
links back to Game overrides. Do not recreate an all-six-overrides editor on
GMM or a global-root editor beside a Game override.

Preserve `LibraryPaths` and `MoveReport` semantics: a safe change moves affected
bytes and restores Junctions; an overlap repair changes the setting and leaves
the old tree untouched. Report failed Junction restores individually. A Game
override affects that Game only; global changes affect inheriting Games.
Preserve refusal for non-NTFS targets and existing recovery/ownership guards
(#284 reference behavior; ADR 0003). No navigation action causes a move.

The Loader remains embedded in GMM; an informational upstream Loader version
does not create a separate Apply action. A newer embedded Loader arrives with
a GMM release (ADR 0001; existing `LoaderVersionStatus`). Model Importer and Mod
updates still require explicit action under the existing defaults (ADR 0004).
This layout change does not alter update policy or add tier switches.

## Attention, recovery, and operation availability

### Attention indicator states

The all-Games `AttentionReport` is an explicit-refresh snapshot, with its check
time and the notice that each action checks its own availability. Preserve this
contract from `AttentionView` and the mutation audit. Its header placement,
compact collapsed form, and ability to expand are settled (#282, #283).

The human decision on #285 keeps the same compact footprint when loud: a
warning icon, warning border/tint, explicit **Needs attention** text, and a
short finding count/summary. Do not auto-expand or use larger or filled heavy
styling. The full report stays behind user expansion. The count describes
**findings**, never a count of broken Mods: an active Game Session also makes
the report unsafe, so wording that implies every finding is a broken Mod would
be false in that state.

| State | Presentation and behavior |
| --- | --- |
| Initial check pending | Compact checking/unavailable state; no “nothing needs attention” claim. Disable duplicate refresh while checking. |
| Successful report, `safe_to_proceed` true | Quiet compact indicator; expansion can show the clean report and check time. |
| Successful report, `safe_to_proceed` false | Loud state, only in this case (#282 constraint 5); use the compact warning presentation decided above (#285 human decision). User expansion exposes the existing findings and their scope. |
| Check failed | Explicit unavailable/error result with Refresh attention. Do not synthesize either boolean result. A retained previous snapshot is labelled as previous. |
| Refresh pending | State that a refresh is underway; any retained report stays a dated snapshot. Do not claim recovery completed until the check succeeds. |
| Expanded | Preserve all non-empty report groups, path/recovery evidence, guidance, check time, and refresh; collapse returns to the header indicator. Expansion itself performs no recovery. |

Rust's `safe_to_proceed` is frontend `safeToProceed`. Do not derive it again from
the selected Game, a count, a Conflict, or an unreadable install path. Conflicts,
available updates, and an ordinary path check failure do not independently
trigger loud attention. In particular, the static prototype's degraded warning
does not override the boolean contract (#282, #285).
Pending and error states remain explicit; they do not borrow a loud trigger
of their own and must not manufacture a false report (#285 human decision).

### Recovery placement and states

These preserve the existing domain safety boundaries while moving surfaces
(#282, #285; CONTEXT.md). Keep the backend's recorded reason and exact paths.

| Recovery kind | Location and required states |
| --- | --- |
| Interrupted reinstall | Inline on its Mod row. Distinguish `junctionWithdrawn` from withdrawal failure: the latter says the Mod **may still be loading** and gives the reason. Saved enabled choice is unchanged. Retry pending, recovered, already recovered, still quarantined, and rejected retry retain their existing feedback. |
| Enable/disable transition | Inline on its Mod row. Show intended action, Junction path, reason, and automatic-startup retry guidance. If `ownerUncertain`, retain the explicit confirmation/producer-retirement action; do not assert the producer exited. Pending/failure/result remain visible. |
| Model Importer evacuation | Full warning on the Game's Settings page; conditional main summary points there. Preserve `retry`, `retireProducer`, and `acknowledgeAndRelease` action distinctions. Releasing a block after identity uncertainty is not a claim that files were restored. Preserve both recorded locations and confirmation text. |
| Interrupted Game launch | Main Game Session area, with missing or recorded child PID distinguished. Keep reservation until the user explicitly confirms the Game is closed and retires it. Show retirement pending/failure; refreshed removal is not proof of process identity. |
| Active Game Session | Main session context names the running Game and retains the keep-GMM-open/Mod-lock explanation. No active session is distinct from session lookup unavailable. A stale session cleaned by the backend gets the existing dismissible ended-unexpectedly notice. |
| Staged Library operation | Expanded attention names operation, Game, staged path, and recovery error or active-owner explanation. Preserve restart-recovery guidance and the affected Game's conditional Library audit route. Do not delete partial bytes from the indicator. |
| Unreferenced folders/duplicate records | Expanded attention summarizes them; the existing per-Game audit owns inspection and confirmed recovery/deletion/duplicate resolution. No inferred name or silently selected duplicate winner. |
| Library root/Mod path overlap | Expanded attention summarizes the overlap; the relevant Library group owns root repair and recorded-path guidance. Distinguish configured root overlap from stranded Mod records. Repairing the root alone does not clear stranded records. |
| Startup Junction reconciliation | Main conditional notice names per-Game failures; other Games are checked independently. Preserve finished/pending state and never report a failed Game as repaired. |

After a recovery action, keep result/error feedback outside any conditional row,
badge, proposal, or notice that the refresh can remove. Preserve stable focus
and the existing live-region announcements. Do not erase an error when the
Settings dialog opens, closes, or changes page, or when a refreshed row
disappears (#285 invalidation constraint and the committed mutation audit).

### Per-surface gates

`safe_to_proceed` is deliberately CLI-shaped. It is a reporting input for the
indicator, **not a global disable switch** (#285). False can describe an active
Game Session or one unreferenced folder. Neither justifies disabling navigation,
Settings, diagnostics, every Game, or every Mod.

Keep existing operation gates and backend checks (#282, #285): Launch respects
session/launch reservation and affected Game recovery; Mod controls respect
session and that Mod's quarantine/transition; importer changes respect that
Game's evacuation; Library operations respect overlapping roots and witnesses
for owned paths. A readable Game with no Model Importer can be configured.
Unreadable state must not invite an install that overwrites unverified files.
Unknown gate queries are not successful checks. Backend refusals remain visible
on the responsible surface; frontend summaries never replace those checks.

## Data contracts and refresh discipline

Reuse existing domain types and Tauri commands. This is a layout specification,
not a new Rust/TypeScript API design (#285). Existing read contracts include
`GameSummary`/`list_supported_games`, `get_game_install_path`, `LibraryPaths`/
`get_library_paths`, `UpdateStatus`/`check_importer_update`,
`ImporterOriginStatus`/`importer_origin_status`, `AttentionReport`/
`attention_status`, `SessionInfo`/`current_session`, and
`get_startup_reconcile_status`. Existing mutation routes include
`set_game_install_path`, `detect_game_install_path`, `set_library_root`,
`set_library_path_for_game`, `install_importer`, `rollback_importer`,
`set_importer_pinned`, and the existing Origin/recovery/Mod commands.

`get_game_install_path` reads the saved setting; it does not prove present
filesystem health. `UpdateStatus.installedVersion` and Origin bookkeeping also
do not provide that proof. Implementation needs a **fallible read-only Game and
Model Importer path-state check**, preserving the uncertainty boundary of the
existing `GameProfile` validator. Name and provide that capability without
calling `set_game_install_path` merely to inspect a path or inventing success
from nullable metadata. This document does not prescribe a new command
signature or domain type (#284 path states; #285).

The [committed mutation audit](../../src/test/path-mutation-audit.md) is the
required refresh inventory (#285). Moving/splitting a surface must carry its
mutation policy, parent callback, error retention, and query keys. In particular:

| Mutation family | Queries to preserve |
| --- | --- |
| Game path save/detection | `installPath/<Game>` and `onboarding/installPaths` on settlement; tabs and Settings share these reads. Refresh the new path-state projection when its underlying path changes. |
| Importer install/rollback/recovery | All `importer` reads and `importerOrigin/<Game>` on settlement, including latest-release data and both main/Settings projections. |
| Origin acceptance/override/dismissal | Preserve each audit row's settlement or atomic-success policy; refresh Origin and importer reads. Global recommendation changes refresh **all Games**. |
| Global/per-Game Library move/reset | Broad `libraryPaths`, `mods`, `libraryAudit`, `conflicts` on settlement, including cached inactive Games. |
| Audit recovery/delete/duplicate resolution | Broad audit, Mods, Conflicts, Mod updates, and Library paths on settlement. |
| Mod enable/disable and recovery | Mods and Conflicts for the affected Game on settlement; preserve Variant and update dependencies for their own actions. |
| Import/adoption | Mods, audit, and Mod updates for the Game on settlement. |
| Launch | Session and interrupted-launch reads on settlement. |
| Proxy save, setup completion/resume | Existing proxy/onboarding refresh and failure retention. |
| Attention | Mount snapshot and explicit refresh only; do not silently add automatic invalidation or polling. |

Success-only refresh remains valid for the audit's atomic writes; operations
that can persist filesystem/recovery state on rejection retain `onSettled`.
Splitting components requires updating that existing inventory's source rows
and retaining their coverage during implementation. Those changes are not part
of this document-only draft. Preserve cached data across navigation; remounting
or using zero stale time is not a substitute for correct invalidation (#285).

## First-run and empty-state landing

The wizard itself is unchanged (#282). After it completes, the main screen
lands on the applicable installed Game. When that Game's successfully loaded
Mod list is empty, the import content occupies its Mod section below setup and presets:
**Adopt**, **Import ZIP**, **GameBanana**, followed by the ZIP drop zone. Each
route names the selected Game and uses its existing command and confirmation
flow (#282, #283). This is not a small toolbar above an empty table.

A Mod query that is pending or failed does not show this successful empty state.
A populated result keeps the existing import toolbar, drop zone, rows,
Variants, Conflict disclosures, and inline recovery. `ModUpdatesPanel` remains
after the content in both empty and populated views (#283). Import pending,
cancelled, success, and failure retain their existing behavior and feedback.

If setup was skipped, retain Resume setup and Run setup again behavior and
their persistent errors. If no install path exists, lead with Add game/setup
access rather than a “setup complete” claim for an arbitrary Game. Opening an
absent Game's Settings page supplies its path editor without requiring a tab
(#282, #284). Creating its tab does not bypass the wizard or install a Model
Importer implicitly.

## Non-goals

The following remain outside this effort (#282, #285):

- Redesigning Mod rows, enabled/disabled grouping, search, sorting, bulk actions,
  or Conflict resolution. v1 warns; users disable a conflicting Mod. It does
  not select a winner (CONTEXT.md).
- Redesigning the first-run wizard or its path-entry flow.
- Deciding the mechanical file split of `src/App.tsx` or defining component code.
- New backend safety policy, Library layout, Source/Variant semantics, update
  policy, Model Importer maintenance, or Loader distribution (ADRs 0001–0005).
- Merging prototypes, creating implementation tickets, closing #285 or the
  map, or enabling automatic merge before human review.

The shell change adds these (#326):

- Transactional settings editing: buffered edits with a real Cancel. It is a
  separate decision, not rejected, and must account for operations that cannot
  be buffered.
- A visual pass. How the application looks is a separate axis from how native
  it feels.
- The selected Mod's docked detail panel, which belongs to #327.

## Implementation acceptance scenarios

These are future implementation checks, not claims that this draft ran the app
(#285: moved components keep coverage and existing tests stay passing).

| Scenario | Required observation |
| --- | --- |
| Three configured Games out of six | Three selectable rows in the Game pane; Gacha in the Library pane; six selectable Settings rows. |
| Either Settings arrival | Status-bar link opens the dialog on its Game; the menu Settings item opens it on GMM; neither dialog contains Launch or a Mod list (#326). |
| Switch Game or GMM page inside Settings | Main selection and list position stay unchanged when the dialog closes. |
| Settings dialog open | The main screen stays behind the dialog and accepts no input; the dialog's only dismiss action is **Close**; no OK, Cancel, or Apply exists (#326). |
| Change a setting, then Close | The change was committed by its own editor before Close; Close reverts nothing and nothing claims it did. A test fails if a control's label promises a reversal the implementation does not perform (#326). |
| Native menu | Settings and **Run setup again** are menu items that dispatch their existing actions; **Run setup again** is unavailable while a reset is pending, and its failure stays visible on the main screen (#326). |
| Application identity | The page shows no `GMM` wordmark and no in-page window bar; the OS title bar carries the name (#326). This covers every route, including first-run setup, whose page title is **First-run setup**; the product name stays in prose there (#364). |
| Status bar | The selected Game's status sits at the bottom of the window, with Game and Model Importer as separately labelled facts and every payload state and wording above (#324, #326). |
| Add absent Game, accept/reject path | Its Settings editor is reachable without a tab; accepted save adds membership; rejection does not; previous main selection is preserved. |
| Healthy/unreadable/missing/absent | Render four distinct outcomes from the path table; keep unreadable saved paths; do not infer version/absence. |
| Saved Game file `NotFound`, or another I/O error | Keep saved configuration; identify confirmed missing file versus cannot-tell failure. Neither becomes “no saved path.” |
| Global root versus Game override | Editors appear only on their proper pages; links name the other scope; move results and inactive-Game refresh remain correct. |
| Populated Library | Variants, one Conflict, a Mod update, and one recovery warning remain usable under their own gates. |
| Confirmed empty Library versus loading/error | Only the successful empty result shows the three import routes as primary content. |
| Attention true/false/error/refresh | Quiet/loud/unavailable/checking are distinct; only false triggers loud; all-Games findings remain a dated explicit-refresh snapshot. |
| One quarantined Mod or active session | Existing scoped locks apply; unrelated navigation/settings are usable; `safe_to_proceed` is not a global gate. |
| Recovery action removes its own row | Stable focus and outcome/error survive disappearance; every affected cached query refreshes on the proper success/settlement boundary. |
| Narrow window and light/dark appearance | Accepted hierarchy and Settings list remain usable; paths/forms wrap without horizontal overflow, as the reference assets demonstrate. The 900x600 minimum and 1100x760 default remain (#351). |
