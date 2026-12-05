# Changelog

All notable changes to Moku. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/). The release workflow publishes
the section of the tagged version as the GitHub release notes.

## [1.0.0] - 2026-12-05

Moku 1.0: Mode tugas (a task card that tracks your time per task and client) and the Dock, together with the
launcher's file search and offline unit conversion, and a lighter Moku when idle.

### Added

- **Mode tugas.** The to-do list now tracks time. A small glass card pinned to a corner of the screen shows the task you
  are working on: ▶ starts a task's clock (starting another one stops the first), ✓ finishes it, and every task shows how
  long it took. Type a task as `Revisi landing page @Studio_Rana ~2j jam 4` and the words become the client, an estimate
  ("sisa ±36 m", "lewat 12 m" once over it) and a due time. The card opens on hover or a click, can be dragged to any
  corner, and is shown or hidden with Ctrl+Alt+J, the tray's "Tugas", or the pill the island shows while a task runs and
  the card is hidden. After 5 minutes without keyboard or mouse (0 to 60, or off) the running task pauses at the moment
  you stopped, and when you are back the card asks "Potong N m?" or "Tetap hitung" (while the island is hidden, in a
  full-screen app or paused, the question waits and nothing is cut unseen); sleep, a locked screen and shutdown
  close the time too, so none is lost or counted twice. "Fokus 25 m" starts the focus timer for the running task (break
  time is never counted). "Laporan" adds the time up per client for a week or a month, stepping back to earlier ones, and
  "Ekspor CSV" writes it to your Downloads folder, ready to open in Excel. The data lives only on this PC, in
  `worklog.jsonl` (the finished stretches of time) and `worklog-run.json` (the one running, saved at most once a minute,
  so a crash loses a minute at most); there is no network. The card's window exists only while it is shown. Set it up in
  Pengaturan → Fokus & pengingat → Mode tugas.
- **Dock.** A glass dock at the bottom of the screen, Mac style. Opt-in, off by default (Pengaturan → Sistem → Dock, or
  "Dock" in the tray menu). It shows your pinned apps (taken once, read-only, from your taskbar pins; File Explorer when
  there are none), a thin separator, then the other running apps, with a dot under every running app. Icons grow under
  the pointer and bounce while an app starts (size 32 to 80, magnification 0 to 100 %; both off under "Kurangi"
  animations). A click starts an app or brings its window forward (the front one is minimised, several windows take
  turns), Shift-click or middle-click opens a new window, the right-click menu lists the app's windows, "Jendela baru",
  "Sematkan di Dock" / "Lepas dari Dock" and "Tutup", pinned icons can be dragged to reorder, and the Start button at the
  left opens the Start menu (right-click: the Win+X menu). Maximised windows stop above the dock. The optional
  "Sembunyikan taskbar Windows" (on by default with the dock, can be unchecked) uses the official Windows taskbar
  auto-hide, which still slides up when the pointer touches the bottom edge, and Moku always puts it back: when the dock
  or the option is turned off, when Moku quits, on "Hapus semua data" (it then stays visible until the next start) and in
  the uninstaller. After a crash the next start puts it back, or, with the dock still on, hides it again; a reboot or an
  Explorer restart brings it back by itself, and with the dock still on Moku hides it again at the next start. Paused from
  the tray, the dock goes and gives the room and the taskbar back. Changes to windows come from shell hooks, not polling,
  and the dock hides for a full-screen app like the island (not for the desktop). An app Windows has no icon for gets a
  plain tile. Its pins live in `dock.json` and its taskbar note in `dock-taskbar.json`.
- **Launcher: files and folders.** Typing in the launcher (Alt+Space) also finds files and folders by name through
  the Windows Search index already on your PC (Moku indexes nothing itself and nothing leaves the PC). Results appear
  below the apps; Enter opens, Ctrl+Enter shows the item in its folder. Programs and scripts found this way are only
  shown in Explorer, never started. The search runs in a helper process (`moku.exe --file-search`) that ends 45 s
  after the launcher closes, so the island's memory is unchanged. Turn it off with "File dan folder" on the launcher
  settings.
- **Launcher: unit and currency conversion,** offline: `10 km ke mil`, `5 kg in lb`, `30 c ke f`, `1,5 jam ke
  menit`, `2 gb to mb` (length, mass, temperature, volume, time, data size; Indonesian and English names, decimal
  comma or point). `100 usd ke idr` uses the rate the Hari ini "Nilai tukar" chip already fetches, in both directions,
  and never makes a request of its own; with the chip off or for another pair the row says so. Enter copies the number.

### Changed

- **The to-do list is now the task list.** There is still one list: the Hari ini tab, the launcher's `todo` / `tugas`
  and `mokuctl todo add` all work on it, and an old `todo.json` loads as it is. The words `@client` and `~estimate` are
  read in all three places, the Hari ini rows get ▶ / ⏸ and the time spent, and `todo` / `tugas` alone in the launcher
  offers "Buka kartu tugas". Three things differ from 0.4: the list belongs to Mode tugas, so it keeps working when Hari
  ini is switched off (with Mode tugas off it behaves exactly like the 0.4 to-do); the limit of 200 counts open tasks only;
  and tasks done more than 30 days ago leave the list (their time stays in the reports).
- **Updating no longer waits ten seconds for the settings window.** The installer used to close every visible window
  of the settings app, including an invisible helper window of its GUI toolkit, so the settings process lost its
  event loop and kept running without a window until it was terminated. It now asks only the real window to close,
  ends a settings window still open after 3 s instead of 10, and the settings app also ends itself shortly after its
  window was closed.
- **Hot corners no longer read the pointer 25 times a second all the time.** The pointer is read every 40 ms while it
  moves or a corner counts down, every 160 ms once it has rested, and not at all while every corner is set to Off.
- **The volume mixer starts the icon helper less often.** An app the shell has no icon for is not asked about again,
  a failed helper is retried after a growing pause instead of being given up on, and apps that appear a few seconds
  apart share one helper run. Each run is logged.

## [0.4.1] - 2026-12-01

Updating from 0.4.0 on shows what it is doing. This release is not code-signed yet.

### Fixed

- **Updating no longer leaves a silent gap.** The updater's installer used to run without a window, so for 10 to
  30 seconds Moku was simply gone; starting the old Moku again in that gap made the installer wait on it, and the
  new Moku then did not replace the one that was running. The installer now opens its window at once ("Memperbarui
  Moku" with a progress bar), starts the new Moku when it is done and closes itself. If it fails, the window says why
  and the previous Moku is started again.

## [0.4.0] - 2026-12-01

A bigger update: settings split by feature and searchable, updates shown as a banner in the settings with a
download bar (and retry when something fails), Quick Look for File Explorer, hot corners, and the lyrics-in-the-pill
fix. Updating from 0.3.x still shows the old update pill once; the banner takes over from 0.4. This release is not
code-signed yet.

### Fixed

- **Lyrics in the pill did not start after a song change** until the island was opened. A new song reset its
  position in the media state, and the position was only read again while the Musik tab was open. It is now read
  again right after every track change (and once more when the player has settled).

### Added

- **Quick Look.** Select a file or folder in File Explorer and press Ctrl+Alt+Space: the island shows an
  image, the start of a text file, a folder's contents, or the name, kind, size and age of anything else, with
  "Buka", "Tampilkan di folder" and "Salin path". Esc, Space, the hotkey again or clicking elsewhere closes it. The
  selection is asked of Explorer through the shell's own COM objects (nothing is injected, no key is sent, the
  clipboard is untouched) and only the start of a file is read, on a worker thread. The hotkey is set in Pengaturan →
  Pintasan; the desktop and other programs' file dialogs are not covered yet.
- **Hot corners (Exposé-style).** Rest the pointer in a screen corner for a moment and its action runs: Task View
  (all windows at once), show the desktop, the notification centre, or Moku's launcher. Off by default; set in
  Pengaturan → Sistem → Sudut layar. A corner only counts at the edge of the whole desktop (not where two monitors
  meet), nothing fires while a mouse button is held (dragging a window to snap it) or a full-screen app is in front,
  and after a trigger the pointer must leave the corner before it can fire again.
- **Update banner in the settings.** Opening the settings now shows a banner across the top of every page:
  "Moku x.y.z tersedia" with "Lihat yang baru" (the release notes) and "Perbarui"; while it downloads, the same
  banner shows a progress bar with the megabytes and percentage, then "Memasang…", and Moku restarts by itself. If
  the island has not checked yet, opening the settings checks (only while "Periksa pembaruan otomatis" is on).
- **Failed updates say why and can be retried.** A download that breaks off is retried twice; after that the banner
  names the reason (connection lost, failed security check, install failed) and offers "Coba lagi" instead of
  dropping the offer. If the installer fails after it stopped Moku, it starts the previous Moku again and leaves a
  note for the next start, so you are never left with no Moku running.
- **Search in the settings.** A box above the sidebar finds a setting by a word of its name, its description or its
  page ("lirik", "cuaca", "adzan") and opens that page. The index is generated from the pages
  (`node app/tools/gen-search-index.mjs`) and a test fails when a title in it no longer exists.

### Changed

- **The island no longer shows updates on the pill.** The "tersedia / Mengunduh / Pembaruan gagal" pills are gone
  (they were the flakiest part of updating); everything about an update lives in the settings banner.
- **An update fixes a stale autostart entry.** If "Jalankan saat Windows menyala" was on but pointed at another copy
  of Moku (a development build, an old portable folder), updating the installed copy now points it at the installed
  one. That stale entry was why an update only opened the release page instead of installing.
- **Settings are split by feature.** The one long "Fitur" page is now an overview of every feature with a switch
  and an "Atur" link, and each feature area has its own page: Musik & lirik, Hari ini, Ibadah, Fokus & pengingat,
  Alat, Sistem, Notifikasi and Agen coding (which now also holds the old Plugin page). The sidebar is grouped
  (Dasar, Fitur, AI & privasi, Lainnya). The lyric switches say what they need ("Nyalakan Tampilkan lirik dulu"),
  and the Musik panel says "Lirik dimatikan" with the page to turn them on, instead of "Lirik tidak tersedia".
  `moku-settings --section` and the launcher's `>` list use the new page keys (`musik`, `hariini`, `ibadah`, `fokus`,
  `alat`, `sistem`, `agen`; `mokulink` and `plugin` are gone).

## [0.3.4] - 2026-11-27

Lyrics of the wrong song are fixed, and you can correct a match yourself. This release is not
code-signed yet.

### Fixed

- **Lyrics of the wrong song.** A lyric is now shown by itself only when it is certainly the right song, and
  otherwise the panel says "Lirik tidak tersedia" (better none than wrong). The artist has to match in every
  kind of request (before, a title-only search accepted another artist's song when the length happened to
  fit), the title has to be the title (equal after ignoring case, accents and punctuation like the comma of
  "because,", or equal without a bracket part; "Because Because Because" is not "because"), and the length
  has to be within 3 s (5 s when artist and title are exact). Among the many duplicate entries LRCLIB has for a
  song, junk entries (a 3 s entry with a whole song of lyrics) are ignored and the pick is the same every time:
  synced, exact length, has an album, lowest id.

### Added

- **Musik: which lyrics these are, and how to correct them.** A caption under the lyrics says "Lirik: Artist –
  Title" as LRCLIB has it ("(pilihanmu)" when you chose it). **"Bukan lagu ini"** moves to the next candidate (a
  looser list: the same artist or the same title, within 10 s), then "Lirik tidak tersedia" and "Coba lagi dari
  awal". **−0,5 s / +0,5 s** shift the lyrics for this song by up to 5 s; the lines, the scheduling and the
  word-by-word highlight follow. **Genius / Musixmatch** open a search page in your own browser (Moku fetches
  nothing from them).
- What you chose is remembered per song, on this PC only (`lyrics-choices.json`, at most 500 songs, deleted by
  "Hapus semua data"); the same song from another player finds it too. A remembered entry is fetched by its id
  (`GET /api/get/<id>`, the same LRCLIB host) instead of searching.

## [0.3.3] - 2026-11-26

A calmer settings app (one accent colour), updating from Settings -> Tentang, and word-by-word lyrics.

### Added

- **Update from Settings → Tentang as well as from the island pill.** The "Pembaruan" card now has
  "Periksa sekarang" (looks for a newer release at once: the same single request to GitHub as the daily
  check, also while "Periksa pembaruan otomatis" is off, and only in a build that has the updater), a
  status line ("Sudah terbaru · dicek 2 menit lalu", "Versi x.y.z tersedia", "Gagal memeriksa: ...") and,
  when a release is on offer, "Perbarui sekarang" with the download progress. After a manual check the
  island shows a short pill too ("Moku sudah terbaru (x.y.z)", the usual offer pill, or "Gagal memeriksa
  pembaruan" with a few words of why). The settings app asks the running island over the existing
  per-user pipe (new request `update`: `status`, `check`, `install`) and only polls while the page is
  open and a check or download is under way; with no island running the page says so and the buttons are
  off. `mokuctl update [status|check|install]` does the same from a terminal.
- **Musik: the sung lyric line lights up word by word, like karaoke.** The line being sung is drawn dim, and a
  bright copy is revealed from left to right with a soft edge that follows the music, in the Musik panel and in
  the lyric pill ("Musik: tampilkan baris lirik di pil"). It is drawn by the compositor (one key-frame animation
  that starts when the line becomes the sung line, nothing redrawn per frame), so playing costs no CPU, and it
  stays in step with pause, resume, seek, a new track, a changed playback rate, closing and reopening the panel
  and any other redraw. A new line fades in and rises a little while the old one fades up and out. The timing is
  **estimated** when the lyrics only have times per line (nearly all of them): the line's singing time is spread
  over its words by length and punctuation, never longer than the line's slot, so a long instrumental break after
  a short line is not stretched across; real word times (enhanced LRC `<mm:ss.xx>`) are used as they are when the
  lyrics have them. Chinese, Japanese and Thai lines are timed per character; right-to-left lines and instrumental
  breaks stay plain. With "Animasi" on "Kurangi" or "Mati" (or Windows animation effects off) the whole line is
  simply bright, as before. Switch: Settings → Fitur → "Sorot lirik per kata" (`media.lyrics_word_highlight`,
  on by default).
- **Lyrics are found for more songs.** Titles from browsers and YouTube are cleaned before the lookup: tags such as
  "(Official Music Video)", "[HD]", "(Lyrics)", "| Lirik", "(Remastered 2011)", "- Topic" / "VEVO" artist names,
  emoji and "feat. X" are removed, and "Artist - Title" in the title field is split when the artist is empty. When
  the exact LRCLIB match fails, Moku now tries the cleaned title with the cleaned artist, then the title alone, then a
  free-text search (at most four requests per song in all, to the same host with the same artist, title, album and
  length); hits must be within 3 s of the song's length, and the right song by name. The player's playback rate is
  followed when it reports one.

### Changed

- **The settings app looks calmer: one accent colour, everything else grey.** The window is a flat,
  near-black cool grey (no purple-to-pink gradient, no glassy translucent cards, no coloured icon tiles).
  Your accent colour (Settings → Tampilan → Warna aksen, still `appearance.accent`) is the only colour left:
  it fills toggles that are on, primary buttons, the selected segment, chip and sidebar item, progress
  bars, links and the focus outline of a text field. Icons are grey, section titles are sentence case
  instead of loud capitals, "segera" is an outlined grey tag, and red appears only for destructive buttons
  and invalid input. Cards have one corner radius and a 1 px border instead of shadows; text uses three
  greys that keep at least 4.5:1 contrast on their surface, and the text on an accent fill switches between
  dark and white by contrast. The accent picker no longer offers red (red means "error"); any `#RRGGBB`
  still works. Nothing else changed: same pages, same controls, same layout. The island itself and the
  Moku logo look as before.

## [0.3.2] - 2026-11-26

Two fixes: the island no longer vanishes when the desktop is shown, and updating from inside Moku no
longer stops at the last step when something still holds Moku's folder. This release is not
code-signed yet.

### Fixed

- **update: the installer waits up to 30 s for Moku to let go of its folder and, if the folder itself stays
  locked, replaces the files one by one; failures name the exact path and list what still runs from the
  folder in the installer log.** A real update once stopped at the last step ("Folder ... sedang dipakai",
  Moku left closed on the old version) because something held the folder for a few seconds (a process still
  shutting down, a scanner, a process whose current directory is inside it). Now the swap retries with a
  growing back-off for up to 30 s and says so ("Menunggu Moku selesai ditutup..."); when the folder rename
  still fails, every file is renamed to `<name>.old-<n>` and the new one moved in (a running exe can be
  renamed, not overwritten), all or nothing, with the `.old-<n>` files deleted afterwards or at the next
  setup run / uninstall. The stop step now looks at the folder once more after a short wait (the island that
  launched the update quits itself, and may have helpers), and gives windows 10 s to close. When a swap
  fails, `%TEMP%\moku-setup.log` has the step, the path, the OS error, the processes still running from
  the folder and the processes the Restart Manager says hold its files.
- **The island no longer disappears when the desktop is shown** (Win+D, "minimize all", clicking the
  empty desktop). Windows reports the desktop window as a full-screen app (`QUNS_BUSY`), and "Sembunyikan
  saat layar penuh" hid the island for it. The desktop (`Progman` / `WorkerW`) is no longer counted, also
  for the shell's own full-screen hint. For the few seconds after leaving the desktop the shell still says
  "busy", so a window with a title bar (a maximized browser, say) is never taken for a full-screen app
  either. Real full-screen video, games and presentations (no title bar) still hide the island.

## [0.3.1] - 2026-11-26

A new island mode so Moku stays out of the way when nothing is going on, plus the code signing and
privacy policies the SignPath Foundation application needs. This release is not code-signed yet.

### Added

- **Island mode "hide when idle"** (`island.hide_when_idle`): the island hides while nothing is going on
  (only the clock) and shows by itself whenever anything is in the pill (music, a timer or focus session,
  a download, charging, a notification ...); it hides again 2 s after the last activity. While hidden,
  resting the pointer on the top edge near it brings it back, as with "hide until the top edge". The
  Island page now has one choice, "Sembunyikan island": Mati | Saat idle | Selalu sampai tepi atas, stored in
  `hide_until_edge` and the new `hide_when_idle` (both default `false`; existing files keep working, and
  both on means "Selalu"). `mokuctl debug state` shows `placement.hide_mode` and `placement.hide_when_idle`.
- **Code signing policy and privacy policy** (`CODE_SIGNING_POLICY.md`, `PRIVACY.md`), linked from the
  README and from the notes of every release: what is signed, who approves a signing request, how releases
  are built, and which network service Moku contacts, when, and what it sends (nothing unless a feature
  is on; no account, no server, no telemetry).
- **Opt-in code signing with SignPath** in the release workflow: when the repository variable
  `SIGNPATH_ORGANIZATION_ID` and the secret `SIGNPATH_API_TOKEN` exist, the three programs and then the
  installer (built from the signed programs) are signed with Authenticode, each after a manual approval in
  SignPath, and the updater's `.sig` and `.sha256` are made over the final signed installer. Without
  them releases are built exactly as before, unsigned. `release.ps1` got `-Stage Build|Package|Finalize` for
  this (the default runs everything, as before); "Releasing" in `app/README.md` lists the variables and the
  two SignPath artifact configurations.

### Changed

- **Licence:** the Moku logo files are GPL-3.0 like everything else; `NOTICE` no longer excludes them.
  The section 7(e) terms stay: no right is granted to use the name "Moku" or the Moku logo to identify a
  modified version, which must use its own name and icon.

## [0.3.0] - 2026-11-25

First public release, at https://github.com/dikaproject/MokuApp. Moku is free software under the
GNU GPL version 3 with the additional terms in `NOTICE` (keep the credit to the official repository;
a modified version uses its own name and icon). It includes everything from 0.1.0 and 0.2.0 plus
seven feature tracks: the polite island (O), screen OCR and smart clipboard actions (L), Tanya AI (M),
Ibadah and Ramadan (N), Hari ini (P), the coding-agent hub and Windows notifications (Q), and phone
transfer with the Shelf converter (R).

### Added

- **Polite island** (track O): Settings → Island chooses the monitor (`primary`, `cursor`, or one by
  device name), the anchor (left, centre, right) with a nudge, and when the island gets out of the way:
  it fades or slides aside when the pointer heads for the area under it, hides until the pointer rests
  on the top edge, hides while an app you listed is in front, and ignores the music of apps you listed.
  "Gerak" has a reduce-motion level (no overshoot, shorter, fades only) besides Normal and Mati. The
  pointer is read only while one of these is on; nothing is recorded or sent.
- **Ibadah and Ramadan** (track N, Settings → Fitur): the Hijri date (also in the Hari ini header, with a
  -2..+2 day correction), prayer times by Kemenag RI or Malaysia JAKIM angles, the imsak and buka puasa
  countdown ring in the island (prominent in the last 30 minutes), "Selamat berbuka" at Maghrib, opt-in
  puasa sunnah reminders (Senin-Kamis, Ayyamul Bidh, Arafah, Tasu'a, Asyura) and an optional adzan sound
  at prayer time (a generated chime or your own file; media Moku paused is the only media it resumes;
  no recording ships with Moku). Off by default.
- **Screen OCR** (track L): press `Ctrl+Alt+T` (or type `ocr` in the launcher, or use the
  "Teks (OCR)" tile in Tangkap), drag a region of the screen, and its text is copied; a pill says
  "Teks disalin · 42 kata" with "Lihat", a card of selectable lines. It uses Windows' own OCR
  engine, so nothing leaves the PC and nothing of the screen is saved. With no OCR language
  installed the pill explains how to add one.
- **Smart clipboard actions** (track L): a colour offers the other notations (HEX / RGB / HSL), a link
  offers a QR code and "Buka", a sum shows its result, minified JSON gets "Rapikan", an Indonesian mobile
  number gets "WhatsApp". A strong match also shows a short pill (off in Settings → Pintasan).
- **One-time codes (OTP)** (track L) are recognised before anything is written: never saved to disk,
  shown as dots, copied back without Windows' clipboard history, and dropped from the history after 60 s.
- **Tanya AI** (track M; Ask AI, off until you turn it on in Settings → Tanya AI): select text in any
  program and press `Ctrl+Alt+A` (or type `? question` in the launcher) to translate (Indonesian and
  English into each other), summarize, explain, fix the writing of, or ask about it, with the answer
  streaming into the island; then copy it, paste it over the selection ("Ganti teks", only on your
  click) or have Moku remember a fact. Works with any OpenAI-compatible provider (presets for OpenAI,
  OpenRouter, Groq, Gemini, DeepSeek, Ollama and LM Studio). Every card shows which host it is sent to
  and what goes along (removable chips, "Lihat yang dikirim"); OTPs, 16-digit numbers and tokens are
  hidden first; clipboard history, notification bodies, screen text, OTPs, agent sessions and precise
  location are never sent. The API key lives in Windows Credential Manager (one per provider host).
  The memory (facts, and an optional 7- or 30-day history) is a local file encrypted with AES-256-GCM,
  its key wrapped by DPAPI; Settings → Memori & Privasi lists, edits, deletes, exports and pauses it.
  After a question is sent, privacy depends on the AI provider you chose; use Ollama or LM Studio to
  keep everything on the PC. The settings app has two new pages (Tanya AI, Memori & Privasi) and the
  first-run guide a sixth step about it.
- **To-do with a time** (track P, Hari ini): a "+ Tambah to-do" field in the panel, edit (pencil or
  double-click) and delete (×). A due time in the words, in Indonesian or English (`rapat jam 3`, `kirim
  laporan besok 09:00`, `nanti malam`, `senin depan`, `30 menit lagi`, `tomorrow 9am`, `in 2 hours`),
  raises a reminder pill at that time with **Selesai** and **Tunda 10 m**. `mokuctl todo add` and the
  launcher's `todo` read the same words. The ambiguous `jam 3` means the next 03:00 or 15:00 (rules in
  the README). Tanya AI can include the open to-dos with their due times, when you allow it.
- **Libur nasional and cuti bersama** (track P) from the public Google holiday calendar: a badge in Hari
  ini on a holiday, the next one listed, and a "Besok libur" pill from 17:00 the evening before. On by
  default when the Windows language is Indonesian.
- **BMKG alerts** (track P): earthquakes (every 2 minutes) raise a pill when they are within your radius
  (300 km of the Hari ini city by default) or M 6 or more anywhere, with magnitude, place, distance, time
  and BMKG's tsunami line in red; each quake is shown once. Weather warnings (nowcast RSS, every 10
  minutes, off by default) for your province. Credit "Sumber: BMKG".
- **Glance chips** (track P) in Hari ini: an exchange rate (Frankfurter, default USD → IDR, every 6
  hours) and the air quality (Open-Meteo US AQI, hourly) with a pill when it goes above 150. Both off by
  default. Settings → Fitur has the switches; `README.md` "Network" lists every host.
- **Coding-agent hub** (track Q): `mokuctl agent-hook --agent claude|codex|gemini` shows a pill per
  session for Claude Code, OpenAI Codex CLI and Gemini CLI, and a permission card for Claude Code and
  Codex (Gemini CLI's hooks can deny but not approve, so it is status only). With the opt-in switch
  "Aturan Selalu izinkan perintah ini" (off by default), a shell-command card offers **Selalu izinkan
  perintah ini**: the exact command becomes a rule (`agent-rules.json`), listed and removable in Settings →
  Notifikasi, that approves that same command, and only that one, from the same agent without a card. Moku
  never writes to an agent's own settings (`docs/agents.md`).
- **Windows notifications on the island** (track Q, Settings → Notifikasi, off by default): the
  notifications of the apps you list (WhatsApp, Telegram, Discord, Outlook, Teams, Signal by default) as a
  pill, with **Salin kode** for a one-time code. Nothing is saved or logged, the text is hidden during
  meetings, and Moku never opens Windows' permission prompt (`docs/notifications.md`).
- **Kirim ke HP** (track R): send a Shelf file to your phone, or receive files and text from it, over the
  same Wi-Fi by scanning a QR code; no app on the phone. A temporary HTTP server listens on your real
  Wi-Fi / LAN address (virtual adapters and VPNs are skipped) only while a transfer is open, with a
  one-time 128-bit token, one device only, and nothing moves before you press "Terima" on the island.
  Received files are streamed to `Downloads\Moku` (2 GB each, never replacing a file) and land on the
  Shelf; a text from the phone shows as a pill with "Salin". Plain HTTP on your network: use it on
  trusted Wi-Fi only. Windows Firewall asks the first time; choose Private networks. Settings →
  Fitur turns it off. `tools\phone-test-client.ps1` is a loopback-only test client.
- **Ubah ke…** (track R) on Shelf files: images (WIC) to JPG / PNG / WebP, audio and video
  (MediaTranscoder) to MP3 / M4A / MP4, with a progress ring on the tile. The result is
  `name (Moku).ext` next to the original and never replaces a file. HEIC / AVIF / WebP decoding needs
  the free Store extensions; the island says so when they are missing.
- A generic QR widget in the UI kit (`ui::qr`, tracks L and R): byte mode, error correction M, versions
  1-10, written from the specification and checked against 17 matrices from an independent encoder and
  a decoder that reads every version and mask back. One encoder serves the clipboard's QR card
  (`qr(text)`) and the phone-transfer card (`qr_image`).

### Changed

- **Licence:** GPL-3.0 with `NOTICE` (section 7 terms) instead of MIT, before anything was
  published. Settings → Tentang names the licence and the official repository.
- **Updater:** on. `REPO` is `dikaproject/MokuApp` and `UPDATE_PUBLIC_KEY` holds the release key.
- The settings app now has 12 pages (Tanya AI and Memori & Privasi were added) and a 6-step first-run
  guide; the launcher's `>` list of settings pages follows.
- The launcher gained `ocr` (as the whole query) and `? question` (Tanya AI). An empty `>` lists all 12 settings
  pages and scrolls (arrow keys, wheel).
- `features/claude` became `features/agents` (the coding-agent hub).
- `net.rs` has a generic `request()` (any method, headers, a body, the response piece by piece with a
  cancel token, redirects off, loopback never through the proxy) besides `get` / `get_text`. It is also
  compiled into the settings app for the "Tes koneksi" button.
- New files in the data folder: `agent-rules.json`, `holiday-eve.txt`, `bmkg-seen.json`, `ai-memory.bin`
  with its `.lock`, and `phone-debug.txt` (debug runs only). "Hapus semua data" removes them with the
  rest; the README lists every one.

### Fixed

- Hover to open: the input window started at the pill's top, 8 DIP below the screen's edge, so a pointer pushed against
  the top edge (the natural way to reach a top island) was over the app behind and nothing opened until the
  pointer came down a little. The input window now reaches up to the monitor's top edge over the width of the pill
  (and of the panel and the split bubble), nothing wider, on every monitor, scale and DPI; a click up there counts
  as a click on the pill. It is also put back where it belongs if the system moved it.
- `net.rs`: a response body is read as it arrives, and an empty URL no longer reaches
  `WinHttpCrackUrl`.
- **Review round of 2026-11-25** (all still unreleased):
  - Hijri: Kemenag's published month starts (1 Muharram 1447 to 1 Muharram 1449 H, with their sources) are
    data, so 1 Ramadan 1447 = 19 Feb 2026, 1 Syawal 1447 = 21 Mar 2026, 1 Muharram 1448 = 16 Jun 2026 and
    25 Nov 2026 = 15 Jumadil Akhir 1448 need no correction; the tabular calendar is used outside that range, and
    the -2..+2 day correction still applies on top.
  - A tsunami pill is its own activity: a later earthquake can no longer replace it, and it stays visible over
    a full-screen app and over `hide_apps` until closed. "tidak berpotensi tsunami" is no warning.
  - Polite island: the pointer timer backs off while the island is away too and is not armed while it is
    hidden (re-armed on show); hide-until-edge keeps any pill with a button and any notification-priority
    activity; follow-the-cursor never moves an open panel, sheet or focused field; a move with the left button
    down (a drag) never moves the island aside; the edge reveal band is 6 px when a monitor is above.
  - Hotkeys: OCR is `Ctrl+Alt+T` and Tanya AI `Ctrl+Alt+A` (the old defaults are taken on many PCs); every hotkey
    (panel, quit, launcher, OCR, AI) shows the same "Pintasan ... dipakai aplikasi lain" pill when it cannot
    be registered; one combination belongs to one feature (the settings refuse it, the island skips the later one
    with a pill); `hide_apps` no longer takes the launcher, OCR and Tanya AI hotkeys away, and a sheet they open
    shows the island while it is open.
  - Codes: any text that is only 4-8 digits is held in memory like an OTP whatever app copied it, OTP messages up
    to 1 KB are handled, and a code in a mirrored notification is masked with dots in the pill and the panel.
  - Hari ini: the two columns are measured against the 360 DIP body and give way (the "next day off" line, then
    agenda rows with "+N lainnya", then to-do rows) instead of being clipped; the to-do header reads "To-do hari ini".
  - To-do times: `malam ini jam 12`, `besok jam 12 malam` and `24:00` are midnight of the next day when a day is
    named, and `WIB` / `WITA` / `WIT` are converted to the PC's time zone.
  - Tanya AI's Ctrl+C fallback and "Ganti teks" put a hold on Moku's own clipboard history (README names the
    remaining Win+V / cloud-clipboard race).
  - Launcher: `ocr reader` is a search, a disabled OCR leaves no dead row.
  - OCR overlay: a half-made bitmap pair no longer leaks, the foreground request is retried, and Esc closes the
    overlay even when it never got the keyboard.
  - Adzan resumes only the media sessions Moku paused (not a sibling session the user had paused); the
    reminder and holiday timers are armed only for something that is due; a failed geocoding is remembered.
  - `*.localhost` is no longer "local" (Tanya AI needs HTTPS for it); `net::get` has a total timeout of three
    times its read timeout.
  - Tests that used the real Credential Manager or DPAPI are `#[ignore]`d (`MOKU_TEST_SYSTEM=1 cargo test -- --ignored`
    runs them), the autostart test no longer races on a shared registry key, and the tests that slept to wait for
    another thread poll for the event with a deadline.
  - The settings sidebar lists Tanya AI and Memori & Privasi before Tentang and fits 12 entries at the smallest
    window; the privacy note is shown in one language; the HP placeholder tab is gone from the island;
    redaction markers read `[disamarkan: kode OTP]`; sample data no longer uses a personal name.
  - Version 0.3.0.

### Security

- Tanya AI sends only to the one base URL you configured (HTTPS, or HTTP for localhost), never follows a
  redirect with your key, and keeps the key in Windows Credential Manager; its memory file is encrypted.
- One-time codes are never written to disk; the phone-transfer server is per transfer, token-gated, one
  device, and approved by you.
- **"Always allow" rules** match exactly the command you approved (no other arguments: `npm test` never allows
  `npm test --script-shell=./x.cmd`, `git grep -O calc` or `find src -delete`), are off by default, refuse
  programs that run other programs (`find`, `make`, `sed`, `awk`, `tar`, `env`, `xargs`, `start`, `explorer`,
  `forfiles`, `rundll32`, `mshta`, `msiexec` ...), and a rule that appeared in `agent-rules.json` without Moku
  writing it waits for your confirmation in Settings ("Aturan izin diubah di luar Moku").
- **Phone transfer** refuses a network Windows calls Public ("Jaringan publik: kirim ke HP dimatikan demi
  keamanan") unless you press "Tetap lanjutkan" for that session, and received files carry the
  Mark-of-the-Web (`Zone.Identifier`, `ZoneId=3`).

## [0.2.0] - not published

Built and tested but never published on its own; it ships as part of 0.3.0.

### Added

- **Installer** `moku-setup.exe`: a per-user install to `%LOCALAPPDATA%\Programs\Moku` with no
  admin rights, a Start Menu shortcut, an entry in Apps & Features, an optional "start with
  Windows" switch, and a silent mode (`/S`). Uninstall from Apps & Features or with
  `moku-setup.exe --uninstall`; it asks before deleting your data in `%APPDATA%\Moku`.
- **Updates**: once a day Moku asks GitHub Releases for a newer version and offers it in the
  island ("Moku x.y.z tersedia" → "Perbarui"). The installer is downloaded over HTTPS from
  GitHub only, and run only if its SHA-256 matches the release's `.sha256` file **and** the
  release's `moku-setup.exe.sig` is a valid ECDSA P-256 signature of that digest by the key built
  into Moku (checked with Windows CNG). Turn it off in Settings → Tentang. The updater stays off
  in a build that has no release repository or no signing key set.
- **App icon and version info**: the "m on a horizon line" icon (16 to 256 px) and a VERSIONINFO
  block are embedded in `moku.exe`, `moku-settings.exe`, `mokuctl.exe` and `moku-setup.exe`; the
  windows, the taskbar and the tray use them.
- **Claude Code live status**: a pill per active Claude Code session (working with a timer,
  needs input, done), driven by hooks. `mokuctl claude-hook` is a native hook command (about 10 ms,
  prints nothing, never slows Claude Code down); the PowerShell script is only needed for the
  permission cards. `mokuctl session` for other agents. Claude Code's English notification text is
  translated in the Indonesian UI.
- **Power and audio**: a charging animation when the charger is plugged in, Bluetooth headset
  battery, and a per-app volume mixer in the Kontrol tab.
- **Kontrol tiles**: three and three, as in the mockup, with a Jangan ganggu tile; the Bluetooth
  tile is tinted when on or connected.
- **Calendar**: meeting heads-up from iCal (ICS) links with a "Gabung" button for Meet, Zoom and
  Teams links, and today's agenda in the Hari ini tab.
- **Downloads**: browser download progress from the Downloads folder (name over size and speed),
  then "Buka", "Folder" and a **Shelf button** that parks the finished file on the Shelf.
- **Launcher** (`Alt+Space`): apps, a calculator, `todo`, `timer` and settings pages, with fuzzy
  matching ranked by use, and **recent Shelf files** as results (programs and scripts are only
  shown in Explorer, never started). The app list and icons come from a short-lived helper
  process (`moku.exe --launcher-index`), so the island never loads the shell's heavy libraries
  for it.
- Release tooling: GitHub Actions CI (tests and a release build on pull requests and pushes to
  `main`), a tag-driven release workflow, `app/tools/release.ps1` for local packaging and
  `app/tools/release-key.ps1` for the signing key.

### Security

- The pipe between `mokuctl` / the settings app and the island is per user
  (`\\.\pipe\moku-<your SID>`, or derived from `MOKU_DATA_DIR` for a test island), named by one
  function. Clients check that the program serving the pipe runs as the same user before they send
  anything (`GetNamedPipeServerProcessId` + token SIDs), so a squatted pipe name cannot receive
  permission requests. Tests and developer scripts use their own pipes and can never reach the
  real island.
- Updates are signed (see above); the checksum alone only proves the download is intact.
- The launcher never starts a program or script found in the Shelf (shown in Explorer instead),
  and a file is never the first row of an empty search. The list of risky extensions is shared with
  the downloads pill and now covers msc, chm, appinstaller, settingcontent-ms, msp, wsc, sct, py, pyw,
  diagcab, iso, img, vhd, vhdx, library-ms, search-ms and website shortcuts as well.
- `moku-setup --deletedata` (and "Hapus semua data" in the settings) delete only Moku's own files and
  folders, never everything in the data folder; the data folder carries a `.moku-data` marker and the
  uninstaller refuses one without it.
- The installer only replaces an existing `Programs\Moku` folder that is Moku's (it has `moku.exe`, or
  our uninstall entry names it, or it is empty) and leaves another running setup's staging folders
  alone; the uninstaller's delayed cleanup runs `%SystemRoot%\System32\cmd.exe` with the paths in
  environment variables (a `%` or `&` in a path cannot change the command).
- AltGr (Ctrl+Alt) types characters in the launcher instead of acting as Alt shortcuts.
- The launcher gives `Alt+Space` back while the island is hidden, and lets only the program it started
  take the foreground (no more "any process").
- The calendar refuses network (UNC) paths as sources, and "Gabung" accepts `HTTPS://` links.

### Changed

- The version lives in one place, `app/Cargo.toml` (`[workspace.package] version`).
- The Rust version is pinned (`rust-toolchain.toml`); CI pins its actions to commit SHAs, builds with
  `--locked` and `-D warnings`, and has read-only permissions except in the release job.
- Mixer sliders are thin with an accent fill; the finished-download pill is capped in width; the
  launcher shows its key hints as key caps and hides its hint while an IME composes; the tab bar
  spaces its tabs evenly for any number of enabled tabs.
- The settings' "Hapus" buttons are clearly red; the update switch is greyed out ("Belum aktif di
  build ini") while the updater is not in the build.

## [0.1.0] - 2026-11-24

First working version (not published).

### Added

- The island: a glass pill at the top of the screen that opens into a panel with tabs on hover
  or click, with the split bubble for a second activity, and the onboarding in the settings app.
- Tabs: Musik (media session, synced lyrics from LRCLIB, live bars), Hari ini (week strip,
  to-do list, weather from Open-Meteo), Sehat (water and eye-break reminders, prayer times),
  Kontrol (Wi-Fi, Bluetooth, dark mode, keep awake, meeting mode, volume and brightness, output
  device), Shelf (park dropped files), Timer (presets, focus with breaks, stopwatch), Clipboard
  (text and image history), Tangkap (screenshots), Monitor (CPU, GPU, RAM, disk, network),
  Notifikasi (`mokuctl` notifications, do-not-disturb, AI permission cards).
- System pills: battery, Caps Lock, internet lost / back, camera and microphone in use, meeting
  detected with a mute button, progress bars.
- `moku-settings.exe` (Slint) with every setting and hot reload, and `mokuctl.exe` (notify,
  progress, ask, todo, debug) over a local named pipe.
- Indonesian UI by default, English available.
