# Desktop Pet
[tuvis-manual-source]: # (<!-- synced-with: 7938f3837fc46a4b520679e8fe362aa8c07ec530 -->)

Built-in companions live in a corner of your screen, watching sessions for you — status, usage, and voice reminders in one place. Since v0.5.8 the default is **tuvis-3D** (a 3D tech rabbit); you can switch back to **Foxbell** (the fox) any time.

![Desktop pet](../img/pet-window.png)

## What the pet is

The default companion tuvis-3D is a 3D tech rabbit floating in a corner of your screen (Foxbell is the fox); their abilities are identical:

- **Status card overhead**: same colors, same meaning as the dashboard (red = waiting for you / yellow = running / green = finished); click the card to jump to the matching terminal;
- **Usage snippet**: hover for about half a second and a popup appears with a token-usage minibar on top of the status card (New input / Cache hit / Output / per-tool totals); after the mouse leaves there is a 2-second grace period — plenty of time to click "Details »";
- **Voice reminders**: playful nudges while waiting, cheers on completion, subtitles synced to audio length; double-click for a little chat. Each pet ships its own voice pack — tuvis-3D 16 clips, Foxbell 31 clips.

![Built-in Foxbell companion](../img/foxbell-pet.png)

## Switching built-in pets

Under "Settings → Notifications & Pet → Switch pet" the built-in list shows tuvis-3D first and Foxbell second; clicking hot-swaps the pet with no app restart. Users upgrading from earlier versions keep their previous pet choice automatically (including legacy `foxbell` selections), and built-ins cannot be shadowed by an external import of the same name.

## Visibility: three switches, one state

1. The 🦊 button **next to the title-bar gear**;
2. "Show / hide pet" in the **system tray** menu;
3. The "Enable pet" switch on the **Settings → Notifications & Pet** card.

All three stay in sync — any one of them turns the pet on or off.

## Follow on startup

"Settings → Notifications & Pet → Follow on startup" is **on** by default: at every launch the pet follows along — even if you hid it last time. If you would rather it stay hidden on startup, turn the switch off; for a temporary hide while running, use any of the three visibility switches above.

## Always on top

The "Always on top" switch (in the settings page and the pet's right-click menu) decides whether the pet sits above everything; while on top it automatically suppresses notification toasts, so the two never fight. This is one half of the pet's dashboard integration — the other half: with the pet enabled, it takes over the completion chime.

> 💡 Click once to wave; double-click to talk. The right-click menu also holds sound / subtitles / gravity physics (pinned-to-cursor dragging, gravity fall on release, throw inertia, squash-and-bounce landing) / Always on top / three size tiers / per-scene action binding / hide — all toggleable on the spot. Since v0.5.8 the gravity physics **defaults to off after every app restart** (re-enable per session; multi-window sync unchanged).

## Pet management

![Switch pet](../img/pet-switch.png)

The "Notifications & Pet" card in settings holds the "Current pet", "Switch pet", "Import pet", and "Manage pets" entries. **Switch pet** is a hot swap in the pet window — no app restart; after a deletion or a switch the active pet is auto-restored. Use the management panel to import, edit a description, rename, delete or switch pets.

![Import pet](../img/pet-import.png)

"Import pet" opens a three-step wizard with three source tabs:

1. **Import from codex**: lists available pets under `~/.codex/pets` on this machine — check and go;
2. **Folder / archive**: pick a local pet directory or a zip package;
3. **petdex online**: browse the petdex.dev gallery first, then paste a pet page link (e.g. `https://petdex.dev/pets/capvolt`) to download and stage it.

The wizard then asks for the pet id, display name, and description, with a spritesheet preview before anything is written. Pets missing voice files degrade gracefully to animation-only; everything else keeps working.

Since v0.3.0 the pet format is open, so external pets go beyond the two built-ins: manifest structure, frame rate, dimensions and voice manifests are fully validated on import. The voice-capable flag stays in two-way sync, and a pet running as animation-only keeps its transient actions.
