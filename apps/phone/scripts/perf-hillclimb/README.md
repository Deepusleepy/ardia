perf-hillclimb: the measuring stick for the phone app's motion, speed and resource use

  apps/phone/scripts/perf-hillclimb/hillclimb android <label> [--commit SHA] [--apk PATH] [--only a,b] [--require-calm]
  apps/phone/scripts/perf-hillclimb/hillclimb android-window <label> <scenario> <part> <seconds> [--fresh]
  apps/phone/scripts/perf-hillclimb/hillclimb ios <label> [--commit SHA] [--app PATH-ON-MAC] [--only a,b] [--device UDID]
                                                  [--require-calm] [--calm-wait SECS] [--calm-load FACTOR]
  apps/phone/scripts/perf-hillclimb/hillclimb bundle <android|ios> <label>
  apps/phone/scripts/perf-hillclimb/hillclimb scenarios

Each run writes one evidence bundle to /tmp/phone-perf/<platform>/<label>/ (PERF_HILLCLIMB_OUT moves the root):
summary.json (every number), summary.md (the tables a rater starts from), <scenario>/<part>.mp4 recordings with their
raw dumps, and frames/<scenario>/<part>/NNNNN.jpg (120 fps on Android, the rate the F4's recorder and display hold, so a
rater can see single dropped refreshes; 30 fps on iPhone, whose simulator recording is too irregular for more). Each recording has one timeline that its inputs, frames and stills share:
  Android  the phone's clock: screenrecord's per-frame stamps, MIUIInput touch down and up lines (each touch's
           release, and its path from the window's touch schedule), START lines for launches,
           the app's PAGELAB search receipt time for keystrokes, and framestats (polled every 0.3 s so its 120-frame
           buffer never drops one), moved from CLOCK_MONOTONIC to epoch through one log line read in both clocks.
  iPhone   the Mac's clock: status bar flashes at known Mac times (simctl status_bar sets the clock to 9:42, then
           9:43, 2 s after the recording starts, and to 9:44, then 9:45, after the last input) place the recording to
           about ±0.2 s (the simulator draws a status bar change late). The recorder keeps frames in the order they
           were shown but sometimes restarts their timestamps part way through, so the analysis splits the recording
           into runs of rising timestamps and places each run by the flashes it holds: the first two clock changes
           are the start flashes and the last two the end flashes (nothing else changes the status bar clock then).
           A run's flashes are fitted with one offset and, when they span 5 s or more, one drift rate (the
           recorder's clock drifts from the Mac's by up to a few hundred ms over a launch); every flash must sit
           within 150 ms of the fit and the drift under 1 s. Runs that overlap by less than 250 ms (within the
           flashes' own uncertainty) are laid end to end and noted; more is refused. Frames before the first flash
           are dropped, and a run between the flashes with no flash of its own leaves the part untimed. Without an
           end flash (older captures), every tap agent-device stamped needs a changed frame within 1 s after it;
           with one, the stamps aren't used, since agent-device's own start sits 0.3 to 0.8 s from the first frame. The verdict, and
           how it was proven or why it was refused, is the part's alignment (summary.md's Alignment table); the
           stills are cut from the placed timeline. Keystrokes are the app's own receipt of each one (PAGELAB search
           local), put on epoch through the PAGELAB time lines that carry both the log's clock and epoch. The simulator gives
           no moment a tap landed, only the window between the press request and its return (a press by label
           spends 2 to 3 s finding its button, so the timed presses use coordinates an untimed rehearsal resolved),
           so a tap's response and settle are reported as unmeasured and its motion is timed from the first frame it
           changed; motion that was already under way at the request is marked ambiguous. A deck open ends before
           the press returns, so the screen has to be still before the request for its motion to count.
           Gestures use agent-device's gesture telemetry, counted from the recording start in its file's name. A
           Simlock simulator's file name has none, so the record start call and the telemetry taps and gestures,
           each inside its timed call, bound that start, and each gesture is bounded like a tap. When telemetry and
           timed gesture calls don't match, each gesture is bounded by its own call. Launches and resumes use the
           harness's own calls.
Frames are decoded once per pass with ffmpeg's showinfo, indexed by its own frame number (a gap fails the analysis
instead of shifting every later frame), and change levels are read from a file, never from interleaved stderr.
Time to a usable page (cold start, warm start, tab switch): each frame from the input on is compared, in the page's
own area (below the status bar and above the bottom 15%, where the bar and its toasts sit) at 192 x 320 grey points,
with the last frame before the next input; the page area must have held still for 0.5 s before
that, and the page is usable at the first frame from which every later frame up to it is within 1% of the points of
it. The final page must have content: one flat colour never counts, and neither does a page with sharp detail (a
step of more than 40 grey levels to the next point) in under 5% of its points, as a title-only card, a loading wash
or a blank surface shows (round 1: those 0 to 2.3%, loaded pages 13 to 18%).
Every scenario's window is checked against a PAGELAB line its inputs should cause (EXPECTED_STATE: the deck opening,
a tab swipe accepted, the tray opening, the sheet dragged, the deck pulled, the launch probe); a window that falls
short is marked invalid in summary.md, and the run exits non-zero naming it (a physical iPhone's windows skip this
check, since its PAGELAB log isn't read). A partial `--only` run on another device than the label's is refused.
An Android window is also marked invalid when its MIUIInput touch downs come from more than one input device (another
process, such as a second agent's touch jar, drove the phone during it) or don't match the touches its schedule sent.
A window whose log shows the app's build line (`PAGELAB build` on Android, `ARDIA build` on iPhone, logged at each
launch) for another commit than the bundle's is marked invalid the same way. Every capture starts with a warm-up: the
app launched onto the long page, then a wait so one-time hints (Android's "Swipe the bar sideways" toast after a
fresh install) show and go, then on Android the Tabs tap must open the deck (PAGELAB deck shown, three tries) and on
iPhone an agent-device relaunch must move Ardia to a new pid on PERF_SIM_UDID, so the harness never measures one
simulator and drives another. Scenarios that start in the deck check that it opened the same way.
The app's lab frame probe has named windows (card open, tab switch, tray open and so on) and two more: `gesture`, any
touch no named window claims, from the touch to one second after the last finger lifts, and `resume`, 1.5 s after the
app comes back to the front. Idle has no probe window on purpose: a probe running would use the CPU idle measures.
Per input the bundle gives the response (input to the first changed frame), the settle (to the last change before
0.5 s of stillness, or before the next input), the motion (first changed frame to that last change) and the frames
in between, each frame counted in one interaction only. A frame changes when any pixel does on Android; on iPhone only
when at least 16 points of the 402 x 874 screen move more than 6 of 255 grey levels, so the deck's slowly drifting
backdrop, the simulator's encoder noise and stray few-point flickers read as still. A tap's motion has to begin by
half a second after its press returns, so motion from a later gesture isn't credited to it. Taps are placed on the Mac's clock
through one ssh read of its time, which lands at the end of that round trip, so the clock offset is that reading minus
the time the reply came back.
Android's framestats polling is best effort and each part reports its polls, failed polls and possible gaps; a window
end is used as the end of the last stillness only when the recorder was still running then (windows are capped at
150 s against screenrecord's 170 s limit). A failed analysis is reported on its part and retried on the next
`bundle` run; a recording that never started or failed to transfer is reported on its part and can't be retried,
so recapture that scenario or window under the same build; and a partial `--only` run of another build into an existing label is refused. Memory is taken after the warm-up, after each scenario (with the app's pid) and at the end. It is in MB for the process tree: the
app plus every WebView renderer on Android (PSS), and the app and the simulator's WebKit processes on iPhone as
phys_footprint (`footprint` on the Mac: what iOS's memory limit counts, compressed and swapped pages included, so the
Mac's own memory pressure doesn't move it; RSS is kept beside it as a secondary figure, since it falls when the Mac
compresses or swaps), with agent-device's runner, test runners and the app's extensions (widgets) listed as excluded.
The capture host (the Mac running the simulator, or corex on Android's adb side) is sampled before and after every
scenario: load average, swap used and memory free. A scenario's timings are marked "host under load" in summary.md
when the 1-minute load is over --calm-load (default 1) times the host's cores, or swap grows more than 128 MB during
it. --require-calm waits up to --calm-wait seconds (default 180) before each scenario for two samples 10 s apart
showing load under that line, at least 20% memory free and swap growing under 64 MB (a busy or unread sample starts
the count again, so --calm-wait under 10 s always refuses), then refuses to go on. The agentos windows
(`android-window`: typing and pinch) don't sample the host, so their notes carry no host mark either way. corex
usually runs at 17 to 24 load on 16 cores from other work, so an Android run there needs --calm-load raised or will
carry the mark. A physical iPhone's
memory is agent-device's sample of the Ardia process alone, without WebKit's processes. rater-brief.md is the brief every rater gets, unchanged
every round, with only the bundle path added. The harness changes no app code and finds nothing by text that a
redesign moves, apart from the coordinates listed under "When the layout moves".

Scenarios (the same names on both platforms):
  idle-baseline            the app resting on a page for 10 s with no input
  cold-start               process killed, app launched onto a page, three times
  warm-start               another app in front, then Ardia back without a relaunch, three times
  deck-open-close          Tabs opens the deck, the focused card closes it, five times
  tab-switch               sideways swipes on the bottom bar, three each way
  page-scroll              six flings down and three up on a long local page
  url-bar-collapse-expand  slow drags down and up that collapse and expand the bar, four times
  search-tray-type         New Tab opens the tray, a query is typed, the tray closes
  settings-sheet-drag      deck More, Settings, then the sheet dragged down, three times
  bar-swipe-to-deck        swipe up on the bar into the deck, card tapped back, four times
  mini-player              a local video plays, another tab opens, the mini player shows (iPhone only)
  pinch-zoom               pinch out and back in on a page

Pages come from fixtures/ (long.html, video.html), served on port 8777: on corex for Android through adb reverse,
on the Mac for the simulator. silent-clip.mp4 for the video page (a test pattern with a silent audio track) is made with ffmpeg on first use and not committed. Every
launch uses the demo data (ArdiaDemo), so tabs and settings are the same each run and real data is never touched.

Android (POCO F4, serial c39d2814, on corex)

  The phone with serial g6vcdmxgydjbrga6 is refused. Run on corex, where adb sees the phones.
  On a phone other agents share through a turn queue, set PERF_ADB to its wrapper (on the F4:
  PERF_ADB=/tmp/phone-perf/f4-adb F4_AREA=<your area>): every adb call, screenrecord included, goes through it, and the
  run stops the moment the wrapper says it isn't your turn.

  1. Lease the phone through agentos: install the build with the agentos install tool (phone f4, the APK path
     below). That lease is what keeps other agents off the phone during the run.
  2. Build the APK if it isn't there: apps/phone/scripts/corex-build <name> <commit> (lab builds are the default,
     and the harness needs a lab build for the app's PAGELAB frame probe). --commit SHA with no --apk builds
     perf-hillclimb-<sha9> that way. Never Gradle on the Mac.
  3. hillclimb android <label> --commit <sha> --apk ~/Developer/ardia-phone-apks/<name>.apk
     It reads the APK's package with the SDK's aapt2 (trying each build-tools version) and refuses one it can't read or
     that isn't the lab app it drives
     (com.ardia.browser.android.dev, PERF_ANDROID_PACKAGE): a release or store APK, such as the Android Release
     workflow's dry run, ignores ArdiaDemo and opens onboarding.
     It installs the APK, locks portrait (cmd window user-rotation lock 0), builds the repo's uhid touch jar
     (apps/phone/test/phone-runs/touch-jar) to /tmp/perf-hillclimb-touch.jar once, and runs every scenario. MIUI
     refuses adb shell input; the jar's own touchscreen isn't refused, and replays each scenario's taps and swipes at
     fixed offsets, so every run gets the same input at the same times. Per scenario: dumpsys gfxinfo reset, a
     screenrecord, the input, then dumpsys gfxinfo, gfxinfo framestats, logcat PAGELAB lines and /proc/<pid>/stat CPU.
     cold-start and warm-start also keep am start -W (LaunchState, TotalTime, WaitTime).
  4. Two scenarios need agentos tools, because MIUI refuses shell key and multi-touch injection. For each, start the
     window in the background, wait for "window open … recording now", then do the agentos steps while it records.
     Their inputs are timed like every other: the pinch's touches from MIUIInput, each keystroke from the app's
     receipt of it.
       search-tray-type, part typing (25 s window):
         hillclimb android-window <label> search-tray-type typing 25 --fresh &
         wait about 6 s for "window open", then with agentos on f4: tap the bar's New Tab button, type
         "swift concurrency" with the type tool, wait 2 s, tap the Close Search area above the tray (top half of the
         screen); repeat once more.
       pinch-zoom, part main (20 s window):
         hillclimb android-window <label> pinch-zoom main 20 --fresh &
         after "window open", agentos gesture on f4: pinch out [[[500,1200],[200,1200]],[[580,1200],[880,1200]]]
         over 400 ms, wait 1.5 s, pinch in [[[200,1200],[500,1200]],[[880,1200],[580,1200]]], wait 1.5 s; twice.
     Each window rewrites the bundle's summary with its part added.
  5. agentos release f4 when done. The F4 is shared: lease it only while capturing and release it within 15 minutes.

iPhone (iOS Simulator on the Mac, T3 device host mac)

  Simulator timings are not device timings; the bundle says so at the top. Never the owner's physical iPhone.

  1. Build a Release lab simulator app on the Mac at the commit, with your own output and derived-data folders:
       ssh mac 'cd <a checkout at the commit with node_modules and Pods> &&
         ARDIA_APK_DIR=/tmp/perfhc-ios ARDIA_SIM_CACHE=/tmp/perfhc-ios/.sim-native \
         apps/phone/scripts/build-sim-app perfhc-<sha9> --commit <sha>'
     build-sim-app is apps/phone/ARCHITECTURE.md's xcodebuild line under scripts/agent/locked xcodebuild, with ARDIA_TEST_BUILD=YES
     and the bundle exported with EXPO_PUBLIC_ARDIA_LAB=true, so the app logs its PAGELAB frame probe.
  2. A simulator of your own: create one (xcrun simctl create PerfHillclimb-iPhone17Pro
     com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro com.apple.CoreSimulator.SimRuntime.iOS-27-0, then boot it),
     then T3's device_list and device_open with hostId mac and its id. device_open returns the agent-device command.
     A simulator leased from a Simlock pool works too: device_open on its host, then PERF_MAC_HOST=<the machine it runs
     on>, PERF_SIM_SET=<Simlock's device set there, as an absolute path such as /Users/<you>/.simlock/devices/ios>
     and PERF_SIM_UDID=<its UDID in that set>. The lease installs the .app from your checkout, so --app is then a
     path on this machine.
  3. AGENT_DEVICE=<that command> PERF_SIM_UDID=<udid> hillclimb ios <label> --commit <sha> --app /tmp/perfhc-ios/perfhc-<sha9>.app
     Every launch, tap, swipe, pinch, typed key and recording goes through agent-device. ssh to the Mac is used only
     for the fixture server, the app's log stream (PAGELAB lines) and ps for CPU. agent-device's own frame sampling
     works only on devices, so iPhone frame times come from the app's frame probe and the recording's cadence.

  A physical iPhone (prepared, not yet run; never the owner's phone without the owner's yes): --device <its UDID>,
  with AGENT_DEVICE bound to that phone (device_open on the Mac it is cabled to, PERF_MAC_HOST that Mac) and an
  AgentDeviceRunner signed for it (agent-device help physical-device). The fixture server binds the Mac's LAN
  address and pages load from it, so the phone must share the Mac's network and the lab build must allow plain http
  to that address. After each window the harness keeps agent-device's perf frames --json (the device's own frame
  health) as device_frame_health; memory is agent-device's perf memory sample; launches, kills and pids go through
  devicectl. A device has no status bar override, so a recording is placed by agent-device's recording start (the
  telemetry file's name) and proven only when each tap and gesture agent-device stamped has a changed frame within
  1 s after it; a run with no stamps or a timestamp restart is refused. CPU and the app's PAGELAB log stream aren't
  read on a device (agent-device's log stream relaunches the app), so the probe tables stay empty there.

Rating a bundle

  Give each rater rater-brief.md and one bundle path, nothing else: not what changed and not earlier scores. One
  rater per platform, each independent. The brief asks for three 1 to 10 scores, an overall score and a ranked list
  of problems with evidence.

When the layout moves

  Android taps are coordinates for a 1080 x 2400 phone in ANDROID_LAYOUT in hillclimb.py: the bar's Tabs, New Tab
  and centre, the deck's focused card and More, the More menu's Settings row, the Close Search area and the sheet's
  grab point. iPhone taps find buttons by accessibility label (Tabs, New Tab, More, Settings, Close Search, the
  "Long Read" card); its swipes are coordinates in points for a 402 x 874 iPhone 17 Pro. When a redesign moves one,
  read the screen with agentos screen (or agent-device snapshot), change the value, and say so in the run's label:
  numbers taken with different input aren't compared.
