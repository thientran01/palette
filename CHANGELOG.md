# Changelog

All notable changes to Palette are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Installed apps self-update at launch, so most users are always on the latest release.

## [Unreleased]

## [1.0.20] - 2026-12-16

### Added

- Search's Songs section shows "Your playlists" under your history picks: playlists you pin come first, then the ones you played most recently. Pin or unpin a playlist from Library with the pin button or Ctrl+P. Enter opens a playlist and Shift+Enter plays it, as in Library.

### Changed

- With Echora word timing on, playing a song all the way through again can now improve its timing. A song whose timing has rough spots (a line Echora couldn't time, or one Palette had to move into place) is learned again on its next full listens, up to three, and Palette keeps whichever listen came out cleaner, so the timing you have is never replaced by a worse one. Songs Echora learned before this update are also learned again once with the new fixes, and keep their current timing until then.

### Removed

- Last.fm suggestions: the "Something different" songs in Search, the "more like this" button in the queue, and the Last.fm key in Preferences. Since December 1 Last.fm only answers these requests for keys whose owner pays for Last.fm Pro, so they failed every time and only showed up while older suggestions were still saved.

### Fixed

- With Echora word timing on, the current line now changes when the singer actually starts it, as Echora heard it, instead of at the lyric file's time. Before, a line that came in late had its row light up early and sit waiting, so the words felt behind. Echora's "oh-oh" lines and bracketed "(oh-oh)" endings also keep Echora's own timing now, rather than an even sweep that was only there to cover for the old model.
- With Echora word timing on, a line Echora placed a few seconds away from its lyric time no longer loses its word timing and shows as a plain line. It keeps Echora's rhythm, moved to start on its own line's time and finish before the next line.
- With Echora word timing on, a line that's all in brackets ("(Ba-da-ba-ba-ba)") no longer lags a line or two behind the song. Echora times these as backing vocals that overlap the lines around them, which a one-line-at-a-time view showed as late. They now keep Echora's rhythm but start on their own line's time and finish before the next line, including in songs Echora has already learned.

## [1.0.19] - 2026-12-13

### Fixed

- Focus mode's album-cover background now shows in the installed app. 1.0.18's security settings blocked the image it's drawn as, so the room stayed plain; test builds don't use those settings, which is why it only showed up after the release.

## [1.0.18] - 2026-12-13

### Added

- Focus mode's background takes its colors from the album cover: the whole cover, blurred and dimmed, fills the room behind the lyrics and controls. It stays still, changes with a cross-fade when the song changes, and keeps the plain background in the light theme.
- The pill now shows previous and next buttons on either side of play/pause when you hover it, so you can skip a song without switching sizes or using the hotkey.

### Changed

- In Focus mode the album cover fades to the next song's cover instead of switching in one frame, and it holds still while the title, artist and lyrics slide on a skip.

### Fixed

- Songs with timed lyrics on LRCLIB no longer show no lyrics because a newer plain-text-only upload matched the exact album name first. A timed match now wins, plain-only answers saved by older versions get one fresh look per launch, and the lyrics cache keeps up to 5,000 songs (it was 500) so favourites stop aging out.
- The five-dot countdown now shows in long instrumental stretches in the middle of a song, not only where the lyrics mark a pause. Most lyrics don't mark one, so a solo or dance break kept the last line lit with no dots. Where a song has word timing, Palette sees where the singer stops and starts again and counts down in between (for example, 1:19 to 1:34 in SOOJIN's "Summer Daze"). The dots also wait for a last word that runs past the lyrics' marked pause.
- Album covers no longer get stuck on the music note or on the previous song's cover. Palette always read the cover fine, but the update that carried it could get lost on the way to the player window, and when it did, nothing asked again for the rest of the song. Now the player asks again for a few seconds when a cover doesn't arrive, any update for a song brings its newest cover, and a song that comes back (skipping back, or Spotify flickering between songs) never reuses its old cover's slot.
- A cover the player attaches late is picked up. Palette used to stop looking 10 seconds into a song, and a song that started with no cover at all was never looked at again unless the player announced it. It now checks again at 20 and 60 seconds and whenever the player reports a change, which also replaces a previous song's cover that stuck around.
- Palette responds to the mouse as soon as it reappears. After hiding it with the hotkey or the tray and bringing it back, it could ignore clicks and hover for up to two seconds, and clicks in that time went to whatever was behind it.

### Security

- Updated the trusted certificate list used for Spotify, LRCLIB, Last.fm and Genius. It still trusted a certificate authority whose keys have leaked, which could have let someone on the same network read your Spotify sign-in, Genius token or Last.fm key. Related security fixes to the connection libraries came with it.
- Palette only ever sends your Spotify sign-in to Spotify's own Web API address, even if a page link from Spotify pointed somewhere else.

## [1.0.17] - 2026-12-09

### Added

- Optional word timing from the Echora Kara model, for a PC where Echora is set up. Echora was trained on singing, so words land on the beat. It runs on that PC's own graphics card, nothing of it ships with Palette, and on any other PC nothing changes. Where it's set up, Preferences gets an "Echora word timing" switch, and turning it off brings back the built-in timing.

### Changed

- Learning a song's word timing finishes about a quarter sooner. After each sync Palette still measured the singer's pitch on held notes (a median of 29 seconds a song), which nothing has shown since held notes stopped swaying in 1.0.14. That step is gone, and saved timing files are smaller.

### Fixed

- Your settings can no longer be wiped by one failed read. If another program (an antivirus scan, a backup) held settings.json at the moment Palette first read it, Palette took the file for empty, and the next setting you changed saved over it: hotkeys, the Last.fm key and the Genius token would all have been lost. Palette now tries the read again, and holds a change in memory until it can.
- A LRCLIB outage no longer leaves songs without lyrics until you restart. When the lyrics service answered with a server error or a "slow down", Palette remembered the song as having no lyrics for the rest of the session. It now treats that as being offline and asks again the next time the song plays.
- Right-clicking the progress bar no longer seeks. It opened the menu and jumped the song to where you clicked.
- Shift+click on a song in Search adds it to the queue, the way Shift+Enter does. It used to play it.
- Disconnecting Spotify sticks even if Palette was renewing its sign-in at that moment. The renewal used to bring the connection back.
- Looking up lyrics no longer fails on a title with certain letters (such as İ) before "feat.".
- Clearing history sticks even when another program holds the history file.
- Songs longer than four minutes no longer make the audio capture pause to copy its recording partway through.
- Screen readers read the lyrics "Now" button's label correctly.

## [1.0.16] - 2026-12-02

### Changed

- The pill no longer shows the song's time. The accent line along its bottom already shows how far in you are, so the title and artist get that room instead and get cut off less. The card and expanded sizes still show the time.
- Dropping the widget near a screen edge no longer snaps it to the edge. It stays exactly where you let go. The only correction left is when part of it hangs off the monitor: then it slides back until it sits flush against that edge.

### Fixed

- Learned karaoke timing no longer disappears from songs you've played many times. Palette kept only 500 songs' timing and deleted the oldest saved once it was full, which was always the song you'd known longest. It now keeps 5,000. A song whose lyrics were downloaded again also lost its timing whenever LRCLIB handed back a different upload of the same lyrics; now it gets the exact lyrics its timing was learned on, and timing that can't be used for the moment is kept instead of deleted. The Lyric syncs panel also shows songs whose lyrics had dropped out of the lyrics cache, which it used to leave out.

## [1.0.15] - 2026-11-20

### Added

- Fix a bad karaoke line yourself. Right-click a lyric line and choose **Tap in this line**: Palette jumps back a few seconds, and you press Space (or hold the mouse on the lyrics) as each word is sung, holding through long notes. A line too fast to tap takes one long press from its first word to its last. **Show this line plain** lights the line whole instead, and **Undo fix** brings back Palette's timing. Fixes are kept apart from the learned timing, so relearning a song never undoes them. Works in the widget and focus mode.

### Changed

- Word karaoke no longer animates a line it's sure it got wrong. When the review is very unsure of a line's words as a whole (about 2 lines in 100), that line lights up as a whole on its timestamp, like plain lyrics, instead of filling word by word at the wrong moments. Lines it's only unsure of in places keep their word timing.
- The pill's waveform is bigger. Its bars are 14px tall and 3px wide instead of 9px by 2px, so they read as a waveform instead of a row of dots, and they move exactly like the card, expanded and focus waveforms.

### Fixed

- Word karaoke no longer wrecks a line when one timestamp in the lyrics is off. Each line is looked for only between its own timestamp and the next one, so a stamp a second or two off left part of the singing outside, and the words got crammed into the wrong spot. These lines often looked "sure", so nothing gave them a second listen and the sync percent stayed high. Palette now looks again for a line that's unsure, or jammed against the edge of where it was looked for, in the gap between the lines on either side it's sure of. It keeps the new timing only when it's more confident in it. On the 79-song test with one line in six stamped 1.5 s late, the badly wrong lines halved (396 to 201) and words more than 300 ms off fell from 16.2% to 9.0%. With on-time stamps they fell from 5.0% to 4.6%. A saved song with a jammed line relearns once on its next full listen.
- Lyrics no longer play their entrance twice when you skip songs. A skip's album or length often arrives a moment after the title, and each late piece made Palette look the lyrics up again and slide them in a second time. The lines now stay put and update in place.

## [1.0.14] - 2026-11-10

### Changed

- Word karaoke fills instead of rising. Each letter brightens as the singing passes through it, and nothing moves: a held note keeps brightening for as long as it's held, a fast line keeps up, and each word finishes exactly as it's sung, with no flash at the end. English no longer hops through letters the singer isn't voicing. Held notes no longer sway with the singer's pitch.
- Word karaoke gives every line it doubts a second listen. With the vocal separator installed, it used to re-hear at most 14 short stretches a song, so songs that doubt many lines (often K-pop, where it doubts about 44% of lines) kept some of them unchecked. Now it re-hears all of them. A song that finishes while another is still syncing waits its turn instead of needing another listen. Saved songs the old limit left short relearn once on their next full listen; the rest stay as they are.
- Listens add up. When a song is learned again, by Relearn or on its own, Palette keeps each line from whichever listen it was surer of, so a bad listen no longer replaces a good one. The new listen is first lined up with the saved timing, using words both are sure of, lines already sure are left alone, and a line is swapped only when the new listen is clearly surer of it. A song with a line it's still unsure of learns again on its next full listens, up to three in all, and stops as soon as a listen improves nothing.
- Word karaoke learns from partial listens. A song started partway in, skipped before the end, or interrupted by a seek, a pause or a switch to another app now saves the lines it heard from start to finish, instead of throwing the whole listen away. A song can be learned in pieces across plays: lines no listen has heard yet show line karaoke and keep the song learning, and the Lyric syncs panel shows it as relearning until they're filled in. A listen needs at least 8 full lines to count, so it can prove it heard the vocals, and a short one costs no processing at all. Before this, a skip after half the song was still fully processed and then discarded.
- Word karaoke keeps what the model heard on each listen (about 0.8 MB a song, in its own folder beside the saved syncs). When an update only changes how Palette reads that, your saved songs are re-synced in the background a minute or two after launch, in a fraction of a second each, instead of each one waiting for its next full listen. Songs saved before this update, or captured from the whole device's sound instead of the player, still relearn by listening.
- Long titles and artist names that don't fit now pan slowly to their end and back instead of being cut off, in the pill, the card, the expanded header, the album view and focus mode. Only text that overflows moves, its edges fade, and it stops while its window is hidden. With reduced motion on, it keeps the ellipsis. Queue and Search rows are unchanged.
- The Lyric syncs panel opens instantly. Every open used to re-read every saved sync and the whole play history, then fetch each cover separately. It now keeps its list and covers, shows them at once and refreshes behind them, and grows in from its button. The first frame after a click went from about 80 ms to about 10 ms.
- Focus mode's waveform plays smoothly. Its large bars are drawn on a canvas at about 60 frames a second instead of stepping at 30, keep their round ends instead of squashing, and take less than half the main-thread time they did.

### Fixed

- Word karaoke's second listen hears the song in stereo. It was built to separate the vocals from the full stereo recording, but outside a debug build the recording reached it as 16 kHz mono, which loses the stereo image and everything above 8 kHz. On the 16-song test that picked stereo, the mono second listen left 17.8% of doubted lines' words more than 300 ms off and the stereo one 14.1%. pulse.log now says which it used.
- Word karaoke copes with lyrics whose timestamps run late. When a whole lyrics file is stamped behind the singing, each line was looked for in a window that opened after the singer had started, and the badly timed words more than doubled: on the 79-song test, 5.0% of words were more than 300 ms off with on-time stamps and 11.1% with stamps 600 ms late. Palette now notices when a song's lines mostly start before their stamps and looks for the whole song again from where the singer is, which brings that back to 5.1%. Songs with on-time stamps are untouched, and a saved song this applies to relearns once on its next full listen.
- A short scrub or a brief pause no longer bends a song's word timing. A jump of less than 2.5 seconds used to pass as jitter in the player's position reports, and the song was saved with part or all of it up to a second or two off. When the player reports as precisely as Spotify does, a jump of more than half a second now ends that part of the listen, keeping the lines heard before it.
- A line sung before the recording started is no longer forced into the audio that's left. Starting a song a few seconds in squeezed its first line into what remained of it and saved that timing. Such a line now waits for a listen that hears it from the start.
- The Lyric syncs panel's "words on time" no longer reads high on hard songs. On a song where the check doubts many lines, even the words it's sure of are right less often, and a line that starts well after its timestamp is off more often. The estimate now counts both. Against 79 hand-timed songs, the ones it scores under 93% used to average 88% estimated against 86% measured and now average 85%, the hardest song went from 81% to 72% against a measured 72%, and 70 of the 79 songs show the same percent as before or one point different. Scores update on their own; nothing needs relearning.
- The karaoke highlight no longer freezes or trails a line behind after Search closes. Closing Search also told the widget it was hidden, so the highlight stopped following the singing (the new line barely lit, the last one left fully lit). This came in with 1.0.13.
- Switching to another release of the song that's playing, such as picking the single from Search while the album version plays, now shows that release's cover in focus mode instead of keeping the old one.
- The widget's corner buttons work on the first click after you leave focus mode. Closing focus left the widget unaware of the cursor until a click, so its buttons stayed hidden and the first click on one, such as Expand to focus, started a window drag instead. The buttons now appear as soon as the cursor reaches them, and a click that still arrives first goes to the button under it.

## [1.0.13] - 2026-11-09

### Changed

- Word karaoke shows the singer's voice. Each letter brightens and floats up into place as it's sung, the highlight flows smoothly through each line instead of jumping from syllable to syllable, and with the vocal separator installed, held notes lift and sway with the singer's pitch and loudness.
- The Lyric syncs panel shows how good each sync is: an estimated share of words on time for each song, a line map where the least sure lines stand tallest, what the second listen fixed, and a Least sure sort. Saved syncs relearn once on their next full listen to keep these details.
- Search is faster. "From your history" shows up within about a third of a second instead of waiting on album covers, and covers it found are remembered across restarts. History loads in 13 steps instead of 63 and filters several times faster, Library loads its lists side by side, and a search you ran in the last five minutes shows results at once.
- A window you can't see no longer receives the waveform. The pre-opened focus window and the widget behind focus mode used to get every update, about 30 times a second.
- Word karaoke uses about 1.3 GB less memory while it learns a song (a peak of about 2.3 GB instead of 3.5 GB) and gives most of it back as soon as the song is done instead of holding it for five minutes. Held notes reuse vocals the second listen already separated, so about half again as many get the singer's pitch and loudness at no extra cost.
- Lyrics take far less work to draw while karaoke plays: about 40% less main-thread time per second in the widget and in focus mode, with no change to how anything looks. Line changes no longer re-read every letter of the song, and a hidden, pre-opened focus window no longer animates karaoke nobody can see.
- Hidden windows stop animating. A Palette window you can't see used to keep drawing at full speed, because Windows never told its page it was hidden: the widget behind focus mode and the pre-opened focus window kept running karaoke, the progress bar and their status checks. Palette now tells each window when it's shown or hidden, and a hidden one does about half the work or less (the widget behind focus mode went from about 140–160 to about 66 ms of main-thread time per second). Everything catches up the instant the window shows.
- Palette uses less memory. Every window used to load the whole 5 MB Japanese and Korean font the moment it showed one character Geist lacks, even the ✓ in "Connected ✓". The font is now cut into Hangul, Japanese and symbol files, and a window loads only the ones it shows: about 18 MB less per window when nothing on screen is Korean or Japanese, about 10 MB less with Korean, about 8 MB less with Japanese. Text looks exactly the same.
- The widget's UI thread stays quiet while you're not touching it. The check that lets clicks pass through the widget's empty edges used to wake it about 85 times a second, and about 250 times a second with the pointer near the widget. It now reads the window's position straight from Windows.
- Word karaoke follows Japanese singing much more closely. It used to listen for every kanji in its Chinese reading (水面 as "shuimian", 一人 as "1 ren"), for っ as "tsu" and for きょ as "ki-yo". っ, small kana and ー are now heard as sung. With the optional Japanese dictionary installed beside the karaoke model, kanji and numbers get their Japanese readings and the particles は and へ are heard as "wa" and "e". On five Japanese songs, lines the aligner doubts went from 45% to 23%. Saved syncs relearn on each song's next full listen.

### Fixed

- Opening focus mode no longer flashes white for a few frames before the room fades in.
- Refreshing Search's "From your history" brings new songs instead of cycling the same few. It used to read only your newest 600 plays (about two days), so it had a couple dozen songs to choose from, and the last row of one refresh became the first row of the next. It now reads your whole history, remembers what it showed you in this part of the day, and won't show a song again until it runs out. Picks weigh how much you've played a song against how long it's been, so refreshes reach deeper favorites. "Forgotten favorite" and "On this day" now actually appear. Opening Search still shows the same set within a morning, afternoon or evening. "Something different" no longer suggests songs you played more than a couple of days ago.
- Word karaoke now learns most Japanese songs. Lyrics with a long-vowel bar (トートロジー), a repeat mark (悠々) or a kanji number (一人) used to make the whole song give up on word sync every time it played, so it stayed on line timing forever (Yorushika's あぶく, for one). Numbers written in digits (By 11, 7個目, 11년째) no longer stop a song either. If a line still has a word Palette can't sound out, only that line stays on line timing.

## [1.0.12] - 2026-11-08

1.0.11 was never published, so 1.0.12 also brings its changes: the last three items under Changed.

### Added

- Search has a section strip: Songs, Library and History. Tab moves between them, and `Ctrl+Alt+L` opens Search on Library.
- Library lists Liked Songs, then your playlists and the ones you follow, recently played first. The playlist that's playing says Playing, and inside it the current song says Now. Typing filters them instantly and finds public playlists on Spotify below. Enter opens a playlist's songs with Play in the header, Shift+Enter plays it, and Esc or the Library link above it goes back.
- History lists everything you've played, grouped by day with play times. The day's header stays pinned at the top as you scroll until the next day replaces it. Each day's header also shows how many songs you played that day and how long you listened. Enter plays a song and Shift+Enter queues it.
- Song credits after the lyrics: who wrote, produced, arranged, recorded, mixed and mastered the song, from Genius. They're grouped by kind (production, songwriting, performers, engineering), with people who share roles on one line, in one type size and two tones: roles in gray, names in white. Once the singing ends, the lyrics glide up to the credits and roll through them at a reading pace, timed to the outro; pausing stops the roll and scrolling takes over. Korean names show their romanization in a quieter tone, and "Credits from Genius" opens the song's Genius page. Paste a free Genius client access token in Preferences → Connectors to turn it on. Songs without a confident match show nothing.
- Each connector in Preferences now links to the page where you create its key (Last.fm, Genius) or manage the app (Spotify dashboard).

### Changed

- Palette now asks Spotify for permission to read your playlists, Liked Songs and recently played. Reconnect Spotify once (Search's Library shows the button) to use Library.
- While Search's "Something different" picks load, the section's title is a placeholder bar too, instead of a real title over empty rows.
- Search's selection, section tabs and Play button now move instantly with the arrow and Tab keys instead of fading behind them. Queueing a song still highlights its row, which now fades out instead of blinking off.
- Search's icons are redrawn at the exact size they're shown, so their lines sit on whole pixels and look sharp. Songs now has a music note instead of a second magnifier, and Library a stack of albums.
- Typing in History searches every song you've played, not just the ones already scrolled into view.
- Text in the widget and Search is sharper on Windows. It now uses ClearType instead of the softer grayscale smoothing that every line had before. The lyric fades at the top and bottom edges look the same but are drawn differently, and the lines around it keep ClearType too. Lines blurred by the depth-of-field effect, the line being sung word by word, and the current line during its brief light-up sweep still use grayscale.
- Holding an arrow key in Search's History now moves one row per key repeat, smoothly. It used to re-format every play time on each press and fall several rows behind.
- Album covers in the player, queue and Search are sharper. Palette now shrinks each cover to the exact pixels of its box with a high-quality filter instead of leaving it to the browser, and Spotify rows load the 300px cover instead of the 64px one, which was blurry at any Windows scaling above 100%.
- Skipping songs, seeking and switching sizes animate more smoothly. The song-change slide and the button presses now run on the graphics card, so they no longer stutter while the new song loads. Queue rows highlight under the cursor right away instead of fading in slowly. The queue panel, the right-click menu and the welcome bubble now grow slightly out of the widget, the cursor and the bubble's pointer as they fade in.
- Switching between lyrics and the queue (in the expanded player and focus mode) no longer shows queue rows printed over lyric lines. The old view fades and softens out quickly before the new one sharpens in, and in focus mode the lyrics no longer blink out when the queue opens or slide down from the top when it closes.
- Focus mode's big album cover is sharp now when Spotify is connected. It shows Spotify's 640px cover instead of the 300px one Windows hands Palette, which was blown up almost 2x.
- Lyrics are calmer: lines fade evenly the further they are from the current one, above and below.
- Focus mode: lyrics fill the right side of the screen.
- Lyric lines wrap more cleanly: short ad-libs like "(oh-oh)" stay on one row, and Korean words no longer split between syllables.
- The current lyric line is the only sharp, full-size line: the others are drawn a little smaller and go softly out of focus the further they are from it, and a new line lights up left to right as it starts. Hovering a line brings it into focus. The accent line beside it now moves with the lyrics as they scroll, so it stays put while each new line slides into it, and it stretches to cover a line that wraps onto two rows. It grows in when singing starts and shrinks away during instrumental breaks.
- Focus mode shows at most three lyric lines above the current one, and on tall screens the current line sits higher to match.
- Karaoke word sync now double-checks itself. Palette measures how sure it is of each word, gives the lines it doubts a second listen on just the vocals, separated from the music, and keeps whichever version it's surest of. On a 79-song test set, words more than 0.3 s off dropped from 5.1% to 3.6%. The second listen needs the Kim Vocal 2 model beside the karaoke model and adds up to about a minute and a half of background work per song. Saved syncs keep showing and relearn the next time each song is played in full.
- Lyrics outside focus mode are a size up, 17px instead of 16px, so most lines fill more of the row. Rows keep the same height, so the panel shows as many lines as before.
- Album covers have a faint light edge, so near-black covers no longer melt into the dark widget.
- In the expanded player the progress bar sits right on top of the play controls instead of floating closer to the lyrics.
- Karaoke word sync is more accurate at the end of songs, before instrumental breaks, on lines that repeat a phrase, and on "ooh"/"ah" adlib lines. Saved syncs keep showing and quietly relearn the next time each song is played in full.
- "Something different" suggestions load much faster. Lookups run side by side, connections are reused, and results are remembered on disk, so a song you play often costs no network at all the next time. When suggestions can't load, the search window now says so instead of quietly leaving the section out.
- Text uses Geist, with Pretendard for Korean and Japanese (so Japanese lyrics no longer mix two fonts), and reads a little firmer on the see-through window.

### Fixed

- Palette's hotkeys now work inside League of Legends and other games that turn off Windows hotkeys while they're focused. Palette now also listens for its chords the way Discord's keybinds do, so they keep working in those games.
- A lyric line no longer jumps from one row to two when it becomes the current line.
- With karaoke words on, the lyrics move to the next line as soon as its first word starts lighting up. Long lines used to stay highlighted after they finished while the next line was already filling.
- Karaoke words on Spotify no longer start up to 0.4 s early on some plays and on time on others. Spotify reports each new song as starting a little before its audio really does, and Palette used to keep that head start for the whole song, by a different amount every play. Now it eases back onto Spotify's timeline in the first couple of seconds, so one word-timing setting fits every song.
- Karaoke words no longer race through each line with no rhythm on songs Palette learned while it couldn't hear the music (for example when Windows wouldn't let it capture Spotify's audio). Those songs now show line karaoke and relearn word timing the next time they play in full, and a listen that doesn't pick up the vocals is no longer saved.
- Skipping a song no longer plays its entrance slide twice. The song's length arrives about half a second after its title, and Palette used to treat that as a second song change.

## [1.0.10] - 2026-10-28

### Fixed

- Album art that fails to load when a song starts now keeps retrying with backoff for about two minutes, and again whenever the player updates the song's details, instead of staying a blank note for the whole track.
- Long track titles in the pill now end in an ellipsis before the waveform instead of running into it.

## [1.0.9] - 2026-10-24

### Fixed

- Search's "Something different" and the queue's more-like-this work again. Last.fm stopped returning similar tracks, so Palette now falls back to similar artists and suggests their top tracks.

## [1.0.8] - 2026-10-20

### Fixed

- Search's "Something different" section no longer goes empty for long listening histories. It now looks further down Last.fm's similar-tracks list and tries more of your songs before giving up, and Palette's log records why the section came up empty.

## [1.0.7] - 2026-10-08

### Added

- "Restart Palette" in the tray menu, for when the window gets stuck (for example, painting black) and needs a fresh start.
- With nothing playing, you can still change the widget's size and open your queue. The expanded view shows the queue under "Nothing playing" instead of an empty box.

### Fixed

- Removing one copy of a song queued twice removes that row. It used to take out the first copy, and could drop the song Spotify was about to play.
- Removing a song Spotify has already been handed says it will still play, instead of looking removed.
- Next no longer does nothing when the next queued song is the one already playing. It plays that song again from the start.

## [1.0.6] - 2026-10-03

### Fixed

- Spotify always takes priority over Apple Music and browser/video sessions, even when paused. Watching or clicking YouTube no longer switches Palette away from an available music app; its display and playback controls use the same priority.

## [1.0.5] - 2026-09-10

Korean karaoke fills for as long as the syllable is sung.

### Changed

- Hangul, kana, and CJK lyric tokens crawl their measured span instead of flashing full in 90 ms. Short English words (`one`, `I`, `oh`) still punch in.

## [1.0.1] - 2026-09-03

A patch for installed 1.0 copies: the focus queue is a setlist again, and launch/playback got lighter.

### Changed

- Focus mode's queue is a reading-width setlist next to the art (room type, duration on the artist line) instead of the widescreen pane that stretched rows to the screen edge.
- Launch and playback are cheaper. Search and Preferences warm after first paint. Lyrics fetches are capped and joined. Position-only media ticks skip the art marshal. Queue reorder no longer re-renders on every pointer move. Expanding toward focus starts warming the takeover window.

### Fixed

- The living-separator preference is applied before any window votes, so a realm no longer flashes the default before the saved setting lands.

## [1.0.0] - 2026-08-31

Palette 1.0. The widget you have been running since 0.7 is the product: free placement, synced lyrics, Search, queue, focus mode, and Spotify Connect. This cut lands the last reliability and polish fixes from the soak, and stamps the version that matches what it already is.

### Added

- Focus mode's open queue becomes a wide right pane (~62%) at ≥1100px, with full-width rows and trailing duration. Narrower takeovers keep the compact art-capped column.

### Fixed

- Search play no longer dismisses and goes silent on failure. `no_device`, `busy`, and `diverged` stay on the Search footer so a dead click is honest. Queue play-now uses the same status copy and no longer caches a failed URI forever.
- Search's empty state seats all seven picks again (4 history + 3 discovery) at the born-at-size 52px row height. History picks without a disk thumb fall back to a Spotify cover instead of the note glyph.
- Queue and Search feedback lines wrap on their own row instead of fighting chrome and clipping mid-word.
- The taskbar no longer covers the widget's bottom edge after switching apps. Palette re-asserts topmost while visible so the shell cannot permanently raise the taskbar over a flush-bottom park.
- Search's "From your history" picks and the queue's Earlier feed no longer surface YouTube videos, anime, or other browser sessions. GSMTC often labels those as Music, so the previous video/image filter let them through; history now keeps Apple Music and Spotify listens only. Already-logged video rows disappear from those surfaces without clearing history.
- A long sung hold no longer jumps the lyric highlight onto the five-dot rest row. LRC only has line starts, and the guessed ≤5s hold was inserting an instrumental break mid-phrase whenever the next stamp was far enough away. Rest dots now appear only for an uploader empty-timestamp marker (and the intro before the first line).

## [0.7.5] - 2026-07-28

A small follow-up to 0.7.4's track-change work: the slide is quicker, and the expanded album view's status line stops moving the waveform.

### Changed

- The expanded album view now seats "No synced lyrics" directly under the artist line — the same place focus mode puts it — and centres the waveform between that line and the progress bar. The caption no longer pushes the bars down, and neither does the "Playing on <device>" tag: the two share one row, the caption answering first and the tag settling into the same seat as it fades.
- Track-change slides are quicker. A skip now completes in one short beat rather than an exit trailing underneath a longer entrance, so skipping repeatedly no longer feels weighed down — a single skip still reads directionally. The album cover's crossfade was brought to the same speed so nothing outlives the swap it belongs to.

## [0.7.4] - 2026-07-23

The placement + track-change release: the widget goes anywhere and stays put, and track changes got one calm, directional grammar.

### Changed

- Placement is free: drag the widget anywhere on screen and it stays exactly where you dropped it. Drop it near an edge and only that axis tidies to a 12px margin — the other keeps its position. The corner magnet is gone.
- The bottom edge offers two snap lines — above the taskbar, or flush with the screen — whichever you're nearer.
- Palette no longer moves itself when another app goes fullscreen. The widget stays where you put it, and the reachable area is the same everywhere. "Hide on fullscreen" is unaffected.
- Track changes slide directionally: skipping forward slides the title (and the big album art, where it's the hero) out left and in right; previous mirrors it. A change Palette didn't initiate drifts forward.
- The waveform no longer runs its track-change announcement — the collapse-to-a-single-dot ladder read as the widget resetting at focus mode's scale. The bars now ride straight through every track change; the sliding title is the track-change beat. (Play/pause settle and bloom are unchanged.)
- Switching tracks no longer flashes the expanded/focus layout through the album or fallback view while lyrics load — the seated view holds until the lyrics verdict lands (or a short grace expires).

### Fixed

- Pill and card modes could throw the widget up to 392px away from where it was released when a drag crossed the middle of the screen.
- A skip's piecemeal metadata delivery could rubber-band the outgoing album cover during the track-change slide.

## [0.7.3] - 2026-07-19

The 1.0-readiness release: the feature arc since 0.7.2 plus a full audit pass — robustness, security, and accessibility hardening across the backend and every window.

### Added

- `Playing on <device>` tag: when Spotify plays on a phone or speaker while this PC is only the controller, the card, expanded, and focus views say where the audio is — explaining a quiet waveform.
- Search's empty state now recommends: "From your history" resurfacing picks plus "Something different" Last.fm-powered discoveries, rotating through the day, with pull-to-refresh (`↑` at the top slot).
- Queue rows added from history carry the album cover, with a glyph fallback for dead art URLs.
- Uninstalling always removes the Spotify tokens from disk; play history, preferences, and caches survive unless the uninstaller's "Delete the application data" checkbox is ticked.
- A Content-Security-Policy on every window.
- Accessibility: track changes are announced to screen readers; history rows can be played now from the keyboard (`Shift`+`Enter`); the hotkey-rebind capture, the right-click menu, and the first-run bubble are fully keyboard-operable.

### Changed

- Focus mode's waveform returned to the horizon — 19 audio-reactive capsules on their own band between the identity stack and the console — and the focus queue became a room-scale content column seated in the lyric column.
- The "Launch mode" preference now actually governs which mode the widget wakes in; the "Seek amount" preference was removed (the UI buttons always hardcoded ±10s — only the hotkeys ever read it).
- Offline is now told apart from missing: lyric captions read "Lyrics unavailable — offline" vs "No synced lyrics" (offline is never cached as a miss), and instructional hints got an AA contrast lift.
- The expanded album view floats its "No synced lyrics" caption between the artist line and the wave instead of leaning the bars into it.
- A design polish pass: one-line alignment across preferences, search, and the queue; bright keycap hint glyphs in Search; and a 16-fix motion sweep.
- Hotkey seeks now spin the transport glyph, exactly like clicking the button.
- Launch got lighter: the play-history index builds in the background instead of on the launch path, and the hidden widget's click-through watcher wakes far less often.
- Rebinding a hotkey now suspends the live shortcuts while capturing, so a currently-bound combo is captured instead of firing its action; modifier-less and shift-only chords are refused (they would swallow ordinary typing).
- Card mode is 6px taller so the album art no longer overflows its row.
- Release logs no longer record the name of the app that was fullscreen (kept to debug builds only).

### Fixed

- In-song silence no longer collapses and re-blooms the separator bars — a settle grace holds them while the track is still playing.
- The separator demotes a silent process capture to the device fallback instead of stranding the bars at zero.
- A rare freeze where a Windows media read on the wrong thread could wedge every in-app control while hotkeys kept working.
- Seeking a short distance — such as clicking a nearby lyric line — no longer flashes the position and lyric highlight backward before catching up.
- Clearing play history now empties the open queue and history feed immediately, not just on the next launch.
- A render error in any window now shows a working "Reload" button instead of an overlay whose clicks fell through to the desktop.
- The queue popover no longer let clicks land on the desktop (or start a window drag) in the gap above a short list.
- Spotify no longer forces a full re-login on a transient rate-limit or an ambiguous error — only genuine dead-session proof clears the tokens.
- Broad robustness hardening: config writes flush to disk before the atomic rename (crash-safe), network responses are size-bounded, internal in-flight guards survive a panic, and Spotify token-file writes are serialized.

### Security

- Trimmed window capabilities to what the app actually uses (dropped the unused open-URL / reveal-path and window-geometry grants), and the generic settings writer now allow-lists keys and caps value size.
- CI and release workflows pin their actions by commit SHA and run with a least-privilege token.

## [0.7.2] - 2026-07-14

The Palette release — the app is now **Palette**.

### Changed

- Renamed the app to **Palette** (installer, tray, windows); the `Ctrl+Alt+S` summon-search is now **Search**. The installer is keyed by product name, so self-updating from a "Pulse" install leaves the old entry side-by-side — uninstall "Pulse" once and re-toggle Start at login.
- Dropped "Segoe UI Variable Display" from the font stack — it rendered thin at UI sizes.
- Recomposed the focus room around the song block.
- The living separator's settle now exits outside-in and its bloom enters inside-out at every size; Search rows swap their "because you played" reason for controls on hover.
- Instrumental-break dots show only for the active break, the row collapses when it ends, and fills fade right-to-left.

### Added

- Preferences window (tray "Preferences…", with "Shortcuts / Help" jumping to hotkeys): Spotify and Last.fm connectors, rebindable global hotkeys (overrides persist; a system-reserved combo reports its failure), playback and general settings, and clearing play history.
- Onboarding: an empty-state nudge, a first-run bubble, and a right-click menu — plus honest gating: Spotify-powered features show an in-app Connect button, and "more like this" hides without a Last.fm key.
- Release logging: a rotating log file with panic capture, plus tray "Open logs"; config writes are now atomic, so a crash mid-write can't truncate settings.
- Housekeeping for the 1.0 push: MIT license, a real README, this changelog, and a CI build+test workflow.

### Fixed

- The media loop could wedge inside an unanswered Windows media read, freezing now-playing while the controls stayed alive — narrowed locking, per-call timeouts, and a watchdog.
- The recurring UI-thread "Application Hang": blocking media reads moved off the main thread at the hotkey and tray entry points, with a liveness watchdog.
- A React render throw can no longer strand the widget — an error boundary and global handlers catch it.
- The history feed could latch stuck after a failed fetch.

## [0.7.1] - 2026-07-13

### Changed

- Play history and up-next surfaces now show music only — podcasts, videos, and other non-music sessions are filtered out.
- The audio-reactive waveform is scoped to the app that is actually playing, so it no longer reacts to Discord voice or game sound effects.

### Added

- Flexible docking: place the widget freely anywhere on screen, with a corner magnet, edge rails, and a dedicated fullscreen seat that clears game HUDs and the taskbar.
- Corner-change glide: moving the widget to a different corner animates its layout to the new seat.

## [0.7.0] - 2026-07-12

The "hands + room" arc.

### Added

- Summon palette (`Ctrl+Alt+S`): a search-and-play command palette — Enter plays now, Shift+Enter queues to up-next, and from silence it starts playback outright.
- Focus mode: a fullscreen now-playing takeover ("Expand to focus") with room-scale lyrics and visualizer views.
- More-like-this: Last.fm similar tracks feed the up-next list.
- Instrumental-break countdown: five accent dots mark instrumental gaps in the lyrics view.

### Changed

- The expanded view now crossfades three peer layers — lyrics, album, and queue — under a fixed now-playing header.

## [0.6.4] - 2026-07-11

### Changed

- Queue-aware skip: pressing next (transport or `Ctrl+Alt+N`) lands on the up-next front when one exists, instead of the player's own next track.

## [0.6.3] - 2026-07-11

### Changed

- Re-seated the queue toggle out of the mode-bracket cluster — bottom-left in card/expanded, and in the pill's hover scrim beside play/pause.

## [0.6.2] - 2026-07-10

### Fixed

- Spotify writes failed with HTTP 411 — POST requests now send a `Content-Length` header, which Spotify's edge requires.

## [0.6.1] - 2026-07-10

### Fixed

- History rows are now actionable — track enrichment and on-demand search resolution wire up play-now and add-to-queue.

## [0.6.0] - 2026-07-10

Queue, history, Spotify, and the presence layer.

### Added

- Up-next queue and play history, surfaced through the "11a" queue & history UI (a corner-aware popover and an in-expanded peer layer).
- Spotify connection via OAuth (PKCE + loopback redirect) from the tray — queue read and play-history enrichment.
- Courtesy conceal: the widget auto-hides while fullscreen content owns its monitor and restores exactly when the episode ends (tray "Hide on fullscreen"); manual intent always wins.
- Resting pulse: a breathing dot for the no-session state, plus a track-change announcement in the living separator.

### Changed

- Lyrics picker prefers original-script (hangul/CJK/kana) synced entries over romanized uploads.
- The shell is now opaque — translucency without blur read as a hole.
- Icon press feedback: a skip pass-through flick and a mode-bracket verb pulse.

## [0.5.1] - 2026-07-09

### Changed

- The window never resizes: it is born at maximum size and every mode change is a CSS glide inside it, with cursor-polled click-through keeping the oversized gutter from eating desktop clicks. Removes per-frame animation shake from resizing the native window.

## [0.5.0] - 2026-07-09

### Changed

- Mode resizing finally feels native — a fixed content plane, frame pacing, and opacity-only enters (also folds in the earlier mock window frame and the animation-spec gap pass).

## [0.4.1] - 2026-07-09

### Changed

- Aligned the anchored mode-control cluster with every mode's transport centerline.

## [0.4.0] - 2026-07-08

### Added

- Expanded view toggle: show album art over lyrics on demand, with a nine-bar living-separator hero.

### Changed

- Dropped the "Now" label from the lyrics return-to-now chip.

## [0.3.0] - 2026-07-08

### Added

- Anchored mode controls: a fixed bottom-right collapse/expand bracket cluster stepping pill ↔ card ↔ expanded.

### Changed

- Tuned the living separator tighter to the music.

## [0.2.2] - 2026-07-08

### Added

- The expanded art view promotes the living separator to a seven-bar hero.

### Fixed

- Cut lyric first-appearance latency with a parallel fetch ladder and latest-wins resolution.

## [0.2.1] - 2026-07-08

### Added

- Tray "Check for updates" with in-label progress feedback.
- Lyrics browsing: a "Now" chip, magnetic re-latch, and a 2s idle resume.

## [0.2.0] - 2026-07-08

First public release.

### Added

- The always-on-top mini player (pill ↔ card ↔ expanded) controlling whatever is playing on Windows through the system media API (GSMTC): Apple Music, Spotify, and browsers.
- Synced lyrics (LRCLIB with disk cache), album-art adaptive accents, an audio-reactive "living separator", corner docking, morphing icons, and a monotonic position clock owning playback time.
- Ships as a per-user NSIS installer — single-instance, opt-in start-at-login — with a GitHub Releases auto-update pipeline and an in-app updater.

[Unreleased]: https://github.com/thientran01/palette/compare/v1.0.5...HEAD
[1.0.5]: https://github.com/thientran01/palette/compare/v1.0.4...v1.0.5
[1.0.1]: https://github.com/thientran01/palette/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/thientran01/palette/compare/v0.7.5...v1.0.0
[0.7.5]: https://github.com/thientran01/palette/compare/v0.7.4...v0.7.5
[0.7.4]: https://github.com/thientran01/palette/compare/v0.7.3...v0.7.4
[0.7.3]: https://github.com/thientran01/palette/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/thientran01/palette/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/thientran01/palette/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/thientran01/palette/compare/v0.6.4...v0.7.0
[0.6.4]: https://github.com/thientran01/palette/compare/v0.6.3...v0.6.4
[0.6.3]: https://github.com/thientran01/palette/compare/v0.6.2...v0.6.3
[0.6.2]: https://github.com/thientran01/palette/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/thientran01/palette/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/thientran01/palette/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/thientran01/palette/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/thientran01/palette/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/thientran01/palette/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/thientran01/palette/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/thientran01/palette/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/thientran01/palette/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/thientran01/palette/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/thientran01/palette/releases/tag/v0.2.0
