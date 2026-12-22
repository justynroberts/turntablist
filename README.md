# Turntablist: milestone 0 engine spike

Site and downloads: https://justynroberts.github.io/turntablist/

One Rust engine core, run two ways: as WebAssembly in a browser tab, and as
native code in a desktop window. Both scratch the same built-in practice
record, or any audio file you give them.

## Layout

| Folder | What it is |
| --- | --- |
| `engine/` | The engine core. No dependencies. Two decks with variable-rate playback and a platter model, plus a mixer (volume per deck, crossfader with smooth and cut curves). 18 tests. |
| `engine-wasm/` | A thin C-style wrapper that exposes the engine to the browser. |
| `web/` | The web shell: page, AudioWorklet, a small static server and a build script. |
| `native/` | The native shell: cpal audio output, a lock-free command queue, an egui window. |
| `dist/turntablist.exe` | The built native app. |

## Run it

Web shell (needs Node and Rust with the `wasm32-unknown-unknown` target):

    node web/build.mjs
    node web/serve.mjs

Then open http://127.0.0.1:4733, press "Load practice record", press Start,
and drag the record or the waveform.

Native shell:

    cargo run -p turntablist-native --release
    dist/turntablist.exe --selftest     (drives the sound device silently and reports)

Tests:

    cargo test -p turntablist-engine

## What the spike shows

- The same engine source builds for both targets with no changes.
- The WebAssembly module has zero imports, so it runs inside an AudioWorklet
  with no JavaScript glue.
- Scratching works by position: the shell says how far the hand moved, and the
  playhead chases that position with a 12 ms time constant.

## Known shortcuts

- Interpolation is 4-point cubic. Fast spins alias; the real engine needs
  band-limited interpolation.
- Both shells have two decks and a mixer. The native window has the two "Happy to help" labels built in (not the painted one) and no light theme.
- `turntablist --snapshot file.png` saves a picture of the native window and quits.
- Both shells have a backing deck (plays straight to the output, past the crossfader) and eight sample pads per deck. A pad either fires once (One-shot) or puts its sound on the platter to scratch (Scratch). Drop a file on a pad to replace its sound.
- The native app embeds Anybody and Azeret Mono (SIL Open Font Licence, texts in `native/fonts`). `tools/woff-to-ttf.mjs` made those files.
- The native window has no title bar and opens filling the screen, laid out for touch: two large decks, eight pads along the bottom of each, and one narrow column between them for the mixer and backing deck. A slim dark handle across the top moves the window when dragged, fills the screen on a double-click, and carries Minimise, Maximise and Close. When the window is not filling the screen, the bottom-right corner resizes it.
- The native app tracks every finger separately, so one hand can scratch while the other works the crossfader or a pad. This has not been tried on a real touch screen.
- The native pitch fader stands beside the record; down is faster.
- Programmed scratches (native app only so far): each deck has a strip above its Start button with Prev and Next to choose from 20 techniques and 6 combos, a drawing of the chosen one (the line is the record hand, dark bands are the fader closed), Repeat or Once, and a Scratch button. The engine plays the pattern on whatever is on the platter, record or pad, at the Scratch tempo set in the Backing panel, and starts on the backing deck's next beat when that is playing. Touching the record takes over. The patterns are written from descriptions of the techniques, not measured from a real DJ, and nobody has listened to them yet.
- Sequences (native): each deck's scratch strip has a sequence button (a list icon). It selects "My sequence" and opens an editor in the record's place: a shelf of the 20 techniques above a grid of 16 numbered places. Drag a move onto the grid, drag it to another place to swap, drag it off to remove it, or press a move to drop it in the next free place. Sequences are not saved when the app closes.
- Icons (native) are from the Solar set by 480 Design (CC BY 4.0), kept in `native/icons` and drawn by the resvg crate; `tools/solar-icons.mjs` regenerates them. Icon buttons say what they do when the mouse rests on them. One-shot pads each have their own outline colour; in scratch mode the pads take the deck's colour.
- Changing the scratch, or editing the sequence, while one is playing changes what plays: on the next beat if the backing deck is running, at once if not.
- Tempo detection (native): loading a backing track finds its tempo and where its beats fall, and sets the Scratch tempo from it. Tested only on the practice beat (found as 92.0). Tracks whose tempo drifts will slip out of time.
- Labels (native): eight record labels are built in. Label on a deck opens a chooser in the record's place; click one to put it on that deck.
- Master tempo (native): programmed scratches follow one master beat. It is the backing deck when that is playing, otherwise the other deck if it is playing a record with a beat (its pitch fader counted), otherwise the number set by hand. A scratch starts on the master's next beat and is held to it while it runs, so it does not drift. The Backing panel shows the master and its tempo; its minus and plus correct the tempo that was found. Sequences are rested out to a whole number of beats.
- There are eight sequences, shared by both decks, on tabs in the editor. They are saved in `turntablist-sequences.txt` beside the program whenever one changes.
- Sync (native): each deck has a Sync button. It sets the deck's pitch so its tempo matches the master's and slides the record so the beats line up. It acts once when pressed; press it again if the master's tempo changes. It needs a beat found on both.
- Loading files (native): there is one record box for both decks, opened with Records in the window handle or the folder button beside a deck's name (a list of tracks you add once with Add files, kept in `turntablist-records.txt` beside the program; each track has an A and a B button that loads it onto that deck and stays lit while it is there), the one in the Backing panel loads a backing track, and Load beside "Pads" arms the pads so the next one pressed gets a sound (right-clicking a pad does the same in one step). The picker offers MP3 and WAV. Dropping a file on a deck, pad or the Backing panel still works.
- Crossfader in a programmed scratch (native): while one plays, the crossfader in the mixer moves with its cuts, snapping away from that deck when the scratch closes the fader. This is a picture of the scratch's own fader; your crossfader setting is kept and comes back when the scratch ends.
- Updates (native): on opening, the program asks GitHub whether a newer release is out. If so, an "Update to ..." button appears in the window handle; pressing it fetches the build for this system and swaps it in, and a second press restarts into it. `turntablist --update` does the same from a command line. Releases are built for Windows, Mac (one file for Intel and Apple silicon) and Linux by `.github/workflows/release.yml` when a tag such as `v0.1.1` is pushed; bump `version` in `native/Cargo.toml` to match first. The builds are not code-signed.
- Splash (native): on opening, the artwork is shown large with the version number and the FintonLabs name for a couple of seconds, then fades to the decks. Any click, touch or key sends it away at once.
- Looks (native): the button in the window handle switches between the dark look and one after the SL-1210MK2 (brushed silver decks, mixer and backing panel with dark lettering and black buttons, a tonearm resting on the record, a black pitch panel, silver platter with four rows of strobe dots and a red lamp, a pitch scale with a green light at zero). The choice is kept in `turntablist-look.txt` beside the program.
- MIDI (native): every MIDI controller plugged in is listened to. The MIDI button in the window handle opens a screen where each control is taught by pressing its row and then using the control; the map is kept in `turntablist-midi.txt` beside the program. It starts with a map for the ION Discover DJ taken from the Mixxx project's mapping (not tried on the hardware). Platters must send relative steps (1 to 63 one way, 127 down to 64 the other). No lights are sent back to the controller. Keys: Z and M start the decks, B the backing deck, 1 to 8 play the pads of the deck last touched.
- In the web shell, Z starts and stops deck A and M deck B.
- The native window is a plain egui window, not the Tauri shell, and uses the
  default shared-mode output (WASAPI on Windows), not ASIO or exclusive mode.
- In the browser the old track is freed on the audio thread when a new one loads.

## Build notes for this machine

`.cargo/config.toml` holds three machine-specific workarounds:

- The gcc driver bundled with the Rust GNU toolchain fails to link here, so
  linking uses Rust's own `rust-lld`.
- The bundled `dlltool` cannot run (it needs an assembler that is not
  shipped), so `tools/llvm-dlltool.exe` is used: a copy of `llvm-ar.exe` from
  the `llvm-tools` rustup component.
- Build output goes to a short temporary path, because this folder's path
  pushes outputs past Windows' 260-character limit.

On another machine, delete those entries or adjust the paths. The Microsoft
(MSVC) toolchain avoids the first two and is what Tauri expects on Windows.

Fonts in `web/fonts` are Anybody and Azeret Mono, both under the SIL Open Font
License; the licence texts sit beside them.
