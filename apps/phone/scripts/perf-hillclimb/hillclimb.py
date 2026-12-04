import argparse
import calendar
import functools
import hashlib
import http.server
import json
import math
import os
import re
import shlex
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2].parent
FIXTURES = HERE / "fixtures"
OUT_ROOT = Path(os.environ.get("PERF_HILLCLIMB_OUT", "/tmp/phone-perf"))
FIXTURE_PORT = 8777
DEVICE_FIXTURE_PORT = 8778
LONG_PAGE = f"http://localhost:{FIXTURE_PORT}/long.html"
VIDEO_PAGE = f"http://localhost:{FIXTURE_PORT}/video.html"
FORBIDDEN_SERIALS = {"g6vcdmxgydjbrga6"}
ANDROID_SERIAL = os.environ.get("PERF_ANDROID_SERIAL", "c39d2814")
ANDROID_PACKAGE = os.environ.get("PERF_ANDROID_PACKAGE", "com.ardia.browser.android.dev")
ANDROID_ACTIVITY = "com.ardia.browser.android.BrowserActivity"
APK_DIR = Path(os.environ.get("PERF_APK_DIR", str(Path.home() / "Developer/ardia-phone-apks")))
IOS_BUNDLE = "com.ardia.browser.ios"
IOS_APP_BINARY = re.compile(r"[.]app/Ardia( |$)")
MAC_HOST = os.environ.get("PERF_MAC_HOST", "mac")
SIM_SET = os.environ.get("PERF_SIM_SET")
SIMCTL = "xcrun simctl" + (f" --set {shlex.quote(SIM_SET)}" if SIM_SET else "")
PHONE_TMP = "/data/local/tmp/perf-hillclimb"

SCENARIOS = [
    ("idle-baseline", "The app resting on a page for 10 s with no input: the CPU and frames it spends doing nothing"),
    ("cold-start", "Cold start: process killed, app launched onto a page, until the first usable frame"),
    ("warm-start", "Warm start: another app brought forward so Ardia goes to the background, then Ardia brought back without a relaunch"),
    ("deck-open-close", "Tap Tabs to open the tab deck, then tap the focused card to close it, five times"),
    ("tab-switch", "Swipe sideways on the bottom bar to switch tabs, three each way"),
    ("page-scroll", "Fling a long page down six times and up three times"),
    ("url-bar-collapse-expand", "Slow drags down and up on a page, which collapse and expand the address bar, four times"),
    ("search-tray-type", "Open the search tray from New Tab, type a query, close it"),
    ("settings-sheet-drag", "From the deck open More, Settings, then drag the Settings sheet down to dismiss it, three times"),
    ("bar-swipe-to-deck", "Swipe up on the bottom bar into the deck, then tap the card back, four times"),
    ("mini-player", "Play a video, switch tab so the mini player shows, then tap the mini player to go back to the video"),
    ("pinch-zoom", "Pinch out and back in on a page"),
]
SCENARIO_NAMES = [name for name, _ in SCENARIOS]

ANDROID_LAYOUT = {
    "tabs": (132, 2275),
    "new_tab": (948, 2275),
    "bar_centre": (474, 2275),
    "focused_card": (573, 1234),
    "deck_more": (953, 151),
    "settings_row": (671, 664),
    "close_search": (540, 600),
    "sheet_grab": (540, 190),
}

EXPECTED_STATE = {
    "android": {
        "cold-start": [(r"PAGELAB perf launch \d+ms", 1, "the app's launch probe")],
        "deck-open-close": [(r"PAGELAB deck shown", 5, "the deck opening"), (r"PAGELAB perf card open \d+ms", 5, "the focused card closing the deck")],
        "tab-switch": [(r"PAGELAB swipe accepted", 6, "an accepted tab swipe")],
        "url-bar-collapse-expand": [(r"PAGELAB glass address hidden", 4, "the address bar collapsing")],
        "search-tray-type": [(r"PAGELAB search open", 4, "the search tray opening")],
        "settings-sheet-drag": [(r"PAGELAB perf sheet drag \d+ms", 3, "the Settings sheet being dragged")],
        "bar-swipe-to-deck": [(r"PAGELAB perf deck pull \d+ms", 4, "the bar swipe pulling the deck"), (r"PAGELAB perf card open \d+ms", 4, "the card tap closing the deck")],
    },
    "ios": {
        "cold-start": [(r"PAGELAB perf launch \d+ms", 1, "the app's launch probe")],
        "deck-open-close": [(r"PAGELAB deck shown", 5, "the deck opening"), (r"PAGELAB perf card open \d+ms", 5, "the focused card closing the deck")],
        "tab-switch": [(r"PAGELAB perf tab switch \d+ms", 6, "a tab switch")],
        "search-tray-type": [(r"PAGELAB perf tray open \d+ms", 3, "the search tray opening")],
        "bar-swipe-to-deck": [(r"PAGELAB perf deck pull \d+ms", 4, "the bar swipe pulling the deck"), (r"PAGELAB perf card open \d+ms", 4, "the card tap closing the deck")],
    },
}
USABLE_SCENARIOS = {"cold-start", "warm-start", "tab-switch"}
USABLE_KINDS = {"launch", "resume", "touch down", "gesture", "swipe", "pan", "fling"}
USABLE_SIZE = (192, 320)
USABLE_MATCH_POINTS = [y * USABLE_SIZE[0] + x for y in range(0, USABLE_SIZE[1], 2) for x in range(0, USABLE_SIZE[0], 2)]
USABLE_EDGE_LEVELS = 40
USABLE_MIN_DETAIL = 0.05
USABLE_TOP_SHARE = 0.065
USABLE_BOTTOM_SHARE = 0.15
USABLE_LEVELS = 24
USABLE_POINTS_SHARE = 0.01
USABLE_BLANK_SPREAD = 6.0
USABLE_QUIET_S = 0.5


def log(message):
    print(f"[hillclimb {time.strftime('%H:%M:%S')}] {message}", flush=True)


def hold(seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        time.sleep(min(0.02, max(0.0, deadline - time.monotonic())))


def run(command, timeout=120, check=False, capture=True, input_text=None):
    result = subprocess.run(command, capture_output=capture, text=True, timeout=timeout, input=input_text)
    if check and result.returncode != 0:
        raise RuntimeError(f"{' '.join(map(str, command))} failed {result.returncode}: {(result.stderr or '')[-600:]}")
    return result


def percentile(values, share):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, math.ceil(share * len(ordered)) - 1))
    return round(ordered[index], 2)


def frame_stats(durations):
    if not durations:
        return None
    return {
        "frames": len(durations),
        "p50_ms": percentile(durations, 0.5),
        "p90_ms": percentile(durations, 0.9),
        "p95_ms": percentile(durations, 0.95),
        "p99_ms": percentile(durations, 0.99),
        "max_ms": round(max(durations), 2),
        "over_8_3_ms": sum(1 for d in durations if d > 1000 / 120),
        "over_16_7_ms": sum(1 for d in durations if d > 1000 / 60),
        "over_33_ms": sum(1 for d in durations if d > 1000 / 30),
    }


class RefuseRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def serves_fixture(port):
    opener = urllib.request.build_opener(RefuseRedirects)
    try:
        with opener.open(f"http://127.0.0.1:{port}/long.html", timeout=5) as response:
            return response.status == 200 and response.geturl() == f"http://127.0.0.1:{port}/long.html" and response.read() == (FIXTURES / "long.html").read_bytes()
    except OSError:
        return False


class FixtureServer:
    def __init__(self):
        handler = functools.partial(QuietHandler, directory=str(FIXTURES))
        try:
            self.server = http.server.ThreadingHTTPServer(("127.0.0.1", FIXTURE_PORT), handler)
        except OSError:
            self.server = None
            if not serves_fixture(FIXTURE_PORT):
                raise SystemExit(f"port {FIXTURE_PORT} is taken by something that doesn't serve fixtures/long.html; free it and run again")
            log(f"port {FIXTURE_PORT} already serves the fixtures; reusing it")
            return
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def ensure_video_fixture(directory):
    target = Path(directory) / "silent-clip.mp4"
    if target.exists():
        return target
    run(["ffmpeg", "-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=120",
         "-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo", "-c:v", "libx264", "-pix_fmt", "yuv420p",
         "-preset", "veryfast", "-c:a", "aac", "-shortest", str(target)], timeout=300, check=True)
    return target


SCREENRECORD_MAGIC = b"#VV1NSC0PET1ME2#"


def screenrecord_walls(video):
    data = Path(video).read_bytes()
    at = data.find(SCREENRECORD_MAGIC)
    if at < 0:
        return None
    offset, = struct.unpack_from("<q", data, at + 20)
    count, = struct.unpack_from("<I", data, at + 28)
    stamps = struct.unpack_from("<%dq" % count, data, at + 32)
    return [(stamp + offset) / 1e9 for stamp in stamps]


def video_frames(video, crop=None):
    rows, duration = frame_rows(video, crop=crop)
    return [(pts, checksum) for pts, checksum, _ in rows if pts >= 0], duration


def frame_rows(video, crop=None, size=None, levels=None):
    chain = (f"crop={crop}," if crop else "") + "showinfo"
    levels_path = None
    if size:
        handle, name = tempfile.mkstemp(prefix="perfhc-levels-", suffix=".txt")
        os.close(handle)
        levels_path = Path(name)
        chain += (f",scale={size[0]}:{size[1]}:flags=area,format=gray,tblend=all_mode=difference,"
                  f"lut=c0='if(gt(val,{levels}),255,0)',signalstats,metadata=print:key=lavfi.signalstats.YAVG:file={levels_path}")
    try:
        info = run(["ffmpeg", "-hide_banner", "-i", str(video), "-map", "0:v:0", "-vf", chain, "-fps_mode", "passthrough", "-f", "null", "-"], timeout=900, check=True)
        levels_text = levels_path.read_text() if levels_path else ""
    finally:
        if levels_path:
            levels_path.unlink(missing_ok=True)
    found = {}
    for match in re.finditer(r"\bn:\s*(\d+)\s+pts:\s*-?\d+\s+pts_time:(-?[0-9.]+)(.*?)checksum:([0-9A-Fa-f]+)", info.stderr, re.S):
        if "pts_time:" in match.group(3):
            raise RuntimeError(f"ffmpeg's showinfo line for frame {match.group(1)} of {video.name} has no checksum")
        found[int(match.group(1))] = [float(match.group(2)), match.group(4), None]
    if sorted(found) != list(range(len(found))):
        missing = sorted(set(range(max(found, default=-1) + 1)) - set(found))
        raise RuntimeError(f"ffmpeg's showinfo skipped frame(s) {missing[:5]} of {video.name}, so frames can't be matched to their times")
    rows = [found[number] for number in range(len(found))]
    if size:
        current = None
        for line in levels_text.splitlines():
            head = re.match(r"frame:(\d+)\s+pts:\S+\s+pts_time:(-?[0-9.]+)", line)
            if head:
                current = (int(head.group(1)) + 1, float(head.group(2)))
                continue
            share = re.match(r"lavfi\.signalstats\.YAVG=([0-9.]+)", line)
            if share and current:
                index, pts = current
                if index >= len(rows) or abs(rows[index][0] - pts) > 0.0005:
                    raise RuntimeError(f"the change level for frame {index} of {video.name} doesn't line up with that frame's time")
                rows[index][2] = round(float(share.group(1)) * size[0] * size[1] / 255)
        unmeasured = [index for index in range(1, len(rows)) if rows[index][2] is None]
        if unmeasured:
            raise RuntimeError(f"no change level for {len(unmeasured)} of {len(rows) - 1} frames of {video.name} (the first is frame {unmeasured[0]}), so stillness can't be told from a missing reading")
    container = re.search(r"Duration: (\d+):(\d+):([0-9.]+)", info.stderr)
    duration = int(container.group(1)) * 3600 + int(container.group(2)) * 60 + float(container.group(3)) if container else None
    return rows, duration


def change_times(frames, times):
    changes = []
    previous = frames[0][1] if frames else None
    for (_, checksum), at in zip(frames[1:], times[1:]):
        if checksum != previous:
            changes.append(at)
        previous = checksum
    return changes


def extract_frames(video, frames_dir, fps, retime=None):
    staging = frames_dir.with_name(frames_dir.name + ".extracting")
    shutil.rmtree(staging, ignore_errors=True)
    staging.mkdir(parents=True)
    chain = (retime + "," if retime else "") + f"fps={fps}:start_time=0,scale=540:-2"
    run(["ffmpeg", "-y", "-loglevel", "error", "-i", str(video), "-vf", chain, "-q:v", "4", str(staging / "%05d.jpg")], timeout=1200, check=True)
    shutil.rmtree(frames_dir, ignore_errors=True)
    staging.rename(frames_dir)
    return len(list(frames_dir.glob("*.jpg")))


def thumbnails(video, size=USABLE_SIZE, top_share=USABLE_TOP_SHARE, bottom_share=USABLE_BOTTOM_SHARE):
    width, height = size
    command = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(video), "-map", "0:v:0", "-vf",
               f"crop=iw:ih*{1 - top_share - bottom_share:.3f}:0:ih*{top_share:.3f},scale={width}:{height}:flags=area,format=gray",
               "-fps_mode", "passthrough", "-f", "rawvideo", "-"]
    decoded = subprocess.run(command, capture_output=True, timeout=900)
    if decoded.returncode != 0:
        raise RuntimeError(f"ffmpeg's thumbnail pass over {Path(video).name} failed {decoded.returncode}: {decoded.stderr.decode(errors='replace')[-300:]}")
    data = decoded.stdout
    step = width * height
    return [data[at:at + step] for at in range(0, len(data) - step + 1, step)]


def points_apart(first, second):
    return sum(1 for index in USABLE_MATCH_POINTS if abs(first[index] - second[index]) > USABLE_LEVELS)


def detail(image, width=USABLE_SIZE[0], height=USABLE_SIZE[1]):
    edges = 0
    for y in range(height - 1):
        row = y * width
        for x in range(width - 1):
            here = image[row + x]
            if abs(here - image[row + x + 1]) > USABLE_EDGE_LEVELS or abs(here - image[row + width + x]) > USABLE_EDGE_LEVELS:
                edges += 1
    return edges / ((width - 1) * (height - 1))


def spread(image):
    mean = sum(image) / len(image)
    return math.sqrt(sum((value - mean) ** 2 for value in image) / len(image))


def usable_page(entries, times, images, end):
    results = {}
    for index, entry in enumerate(entries):
        if entry["kind"] not in USABLE_KINDS:
            continue
        start = entry.get("request_s", entry["rec_s"])
        following = entries[index + 1] if index + 1 < len(entries) else None
        limit = following.get("request_s", following["rec_s"]) if following else end
        window = [k for k, at in enumerate(times) if start <= at < limit or (following is None and start <= at <= limit)]
        if not window:
            results[index] = {"usable_ms": None, "usable_note": "no frame between this input and the next"}
            continue
        allowed = len(USABLE_MATCH_POINTS) * USABLE_POINTS_SHARE
        last_change = None
        for k in window:
            if k > 0 and points_apart(images[k], images[k - 1]) > allowed:
                last_change = times[k]
        quiet_from = last_change if last_change is not None else times[window[0]]
        if limit - quiet_from < USABLE_QUIET_S:
            boundary = "the next input" if following is not None else "the end of the recording"
            results[index] = {"usable_ms": None, "usable_note": f"the page area was still changing {(limit - quiet_from) * 1000:.0f} ms before {boundary}, so it never held a page to compare with"}
            continue
        reference = window[-1]
        if spread(images[reference]) < USABLE_BLANK_SPREAD:
            results[index] = {"usable_ms": None, "usable_note": "the page the input ends on is blank (one flat colour), so no usable page was reached before the next input",
                              "settled_frame_s": round(times[reference], 3)}
            continue
        shown_detail = detail(images[reference])
        if shown_detail < USABLE_MIN_DETAIL:
            results[index] = {"usable_ms": None, "settled_frame_s": round(times[reference], 3), "page_detail": round(shown_detail, 3),
                              "usable_note": (f"the page the input ends on has detail in {shown_detail:.1%} of its points, under the {USABLE_MIN_DETAIL:.0%} a page with content has, "
                                              "so it is a placeholder, a wash or a blank surface and no usable page was reached before the next input")}
            continue
        first_match = reference
        for k in range(reference, -1, -1):
            if points_apart(images[k], images[reference]) > allowed:
                break
            first_match = k
            if times[k] < start:
                break
        at = max(times[first_match], start)
        found = {"usable_ms": round((at - start) * 1000), "usable_at_s": round(at, 3), "settled_frame_s": round(times[reference], 3), "page_detail": round(shown_detail, 3),
                 "usable_from": "the input's request" if "request_s" in entry else "the input"}
        if "request_s" in entry:
            found["usable_ms_from_return"] = max(0, round((at - entry["rec_s"]) * 1000))
        results[index] = found
    return results


def interactions_from(inputs, changes, end, frames=None, settle_gap=0.5, decoded=None):
    results = []
    for index, event in enumerate(inputs):
        bounded = "request_s" in event
        start = event["request_s"] if bounded else event["rec_s"]
        following = inputs[index + 1] if index + 1 < len(inputs) else None
        limit = (following.get("request_s", following["rec_s"]) if following else end)
        moving = [at for at in changes if start <= at < limit]
        onset = moving[0] if moving else None
        settled_at = None
        for at, after in zip(moving, moving[1:] + [limit]):
            if after - at >= settle_gap:
                settled_at = at
                break
        entry = {**event, "settled_before_next_input": settled_at is not None}
        if bounded:
            entry["response_ms"] = None
            entry["response_note"] = (f"unmeasured: the simulator took this {event['kind']} somewhere in the {round((event['rec_s'] - event['request_s']) * 1000)} ms it is bounded to; "
                                      "motion is timed from its first changed frame")
            moving_at_request = any(start - settle_gap < at < start for at in changes)
            began_after_return = onset is not None and onset > event["rec_s"] + settle_gap
            if moving_at_request or began_after_return:
                entry["motion_note"] = ("the screen was still moving at the start of this input's bound, so this motion can't be told from earlier motion" if moving_at_request
                                        else "no motion began within half a second after this input's bound, so later motion isn't credited to it")
                onset, settled_at = None, None
                entry["settled_before_next_input"] = False
            entry["settle_ms"] = None
            entry["settle_from"] = "not timed from the input on the simulator; see motion_ms"
        else:
            entry["response_ms"] = round((onset - start) * 1000) if onset is not None else None
            entry["settle_ms"] = round((settled_at - start) * 1000) if settled_at is not None else None
            entry["settle_from"] = "the input"
        entry["motion_onset_s"] = round(onset, 3) if onset is not None else None
        entry["motion_ms"] = round((settled_at - onset) * 1000) if settled_at is not None and onset is not None else None
        if event.get("release_s") is not None:
            release = event["release_s"]
            entry["held_ms"] = round((release - event["rec_s"]) * 1000)
            after = [at for at in changes if release <= at < limit]
            stopped = None
            if not after:
                stopped = release
            else:
                for at, later in zip(after, after[1:] + [limit]):
                    if later - at >= settle_gap:
                        stopped = at
                        break
            entry["after_release_ms"] = round((stopped - release) * 1000) if stopped is not None else None
            entry["after_release_note"] = ("the finger's time on the screen is held_ms; after_release_ms is from the release to the last change before stillness, "
                                           "so a drag's own length is kept apart from the motion that runs on once it is let go")
        if settled_at is not None:
            in_span = lambda at: start <= at <= settled_at
        else:
            in_span = lambda at: start <= at < limit
        if frames is not None:
            entry["frames"] = frame_stats([duration for at, duration in frames if in_span(at)])
        else:
            shown = [at for at in (moving if decoded is None else decoded) if onset is not None and onset <= at < limit]
            cadence = [round((b - a) * 1000, 2) for a, b in zip(shown, shown[1:]) if in_span(b)]
            entry["recording_cadence"] = frame_stats(cadence)
        results.append(entry)
    return results


def recording_analysis(video, frames_dir, fps, walls=None, epoch0=None, inputs_epoch=None, frames_epoch=None, window_end_epoch=None, ios=None, usable=False):
    if not video.exists() or video.stat().st_size == 0:
        return {"error": "no recording"}
    timing_note = None
    retime = None
    cut_epoch = None
    alignment = None
    if ios is not None:
        if "error" in ios:
            return {"error": ios["error"]}
        alignment = ios["alignment"]
        container = ios["container"]
        frames = ios["frames"]
        moved = ios["moved"]
        output_index = ios["output_index"]
        if ios["epochs"] is not None:
            epoch0 = ios["epochs"][0]
            times = [at - epoch0 for at in ios["epochs"]]
            retime = ios["retime"]
            cut_epoch = ios["cut_epoch"]
            clock = "the Mac's clock, through the sync flashes (alignment says how)"
        else:
            epoch0 = None
            times = [at - frames[0][0] for at, _ in frames]
            clock = "pts"
            timing_note = f"input timing unavailable: {alignment['reason']}, so its inputs are left untimed"
    else:
        frames, container = video_frames(video)
        output_index = list(range(len(frames)))
        moved = None
        if not frames:
            return {"error": "no frames decoded"}
        times = [at - frames[0][0] for at, _ in frames]
        clock = "pts"
        if walls is not None:
            if len(walls) == len(frames):
                times = [wall - walls[0] for wall in walls]
                epoch0 = walls[0]
                clock = "screenrecord frame stamps (phone clock)"
            else:
                epoch0 = None
                timing_note = f"input timing unavailable: the recording carries {len(walls)} frame stamps for {len(frames)} decoded frames"
        elif epoch0 is None and inputs_epoch is not None:
            timing_note = "input timing unavailable: the recording couldn't be placed on the clock the inputs use"
    if not frames:
        return {"error": "no frames decoded"}
    if moved is not None:
        changes = [at for count, at in zip(moved[1:], times[1:]) if (count or 0) >= IOS_MOVED_POINTS]
        decoded = times[1:]
        change_rule = (f"a frame changes when at least {IOS_MOVED_POINTS} points of the {IOS_POINTS[0]} x {IOS_POINTS[1]} screen move more than {IOS_STILL_LEVELS} of 255 grey levels "
                       "from the frame before; the deck's drifting backdrop, the simulator's encoder noise and stray few-point flickers stay under that, so they read as still")
    else:
        changes = change_times(frames, times)
        decoded = None
        change_rule = "any change to a frame's pixels"
    covered = times[-1]
    if cut_epoch is not None and epoch0 is not None:
        covered = min(covered, cut_epoch - epoch0)
        changes = [at for at in changes if at < covered]
        decoded = [at for at in decoded if at < covered] if decoded is not None else None
    window_end = window_end_epoch - epoch0 if epoch0 is not None and window_end_epoch else None
    end = max(covered, window_end) if window_end is not None and cut_epoch is None else covered
    extracted = extract_frames(video, frames_dir, fps, retime)
    intervals = [round((b - a) * 1000, 2) for a, b in zip(changes, changes[1:]) if 0 <= (b - a) < 0.25]
    result = {
        "timeline": f"seconds from the recording's first kept frame, by {clock}",
        "recording_first_frame_epoch": round(epoch0, 3) if epoch0 is not None else None,
        "container_duration_s": round(container, 3) if container is not None else None,
        "last_frame_s": round(times[-1], 3),
        "window_end_s": round(window_end, 3) if window_end is not None else None,
        "recording_note": "the recorder writes a frame only when the screen changes, so a still ending isn't in the file; window_end_s is used as the end of the last stillness only when the recorder was still running then",
        "change_rule": change_rule,
        "timeline_whole": (alignment or {}).get("verdict") == "proven" if alignment is not None else None,
        "frames_in_recording": len(frames),
        "changed_frames": len(changes),
        "frames_extracted": extracted,
        "frames_fps": fps,
        "frame_file_time": f"frame n is at (n - 1) / {fps} s on this timeline",
        "change_cadence_while_moving": frame_stats(intervals),
    }
    if alignment is not None:
        result["alignment"] = alignment
    if timing_note:
        result["input_timing"] = timing_note
    if epoch0 is not None and inputs_epoch is not None:
        inputs = []
        for event in inputs_epoch:
            entry = {"kind": event["kind"], "rec_s": round(event["epoch"] - epoch0, 3)}
            if event.get("request_epoch") is not None:
                entry["request_s"] = round(event["request_epoch"] - epoch0, 3)
            if event.get("release_epoch") is not None:
                entry["release_s"] = round(event["release_epoch"] - epoch0, 3)
            if event.get("path") is not None:
                entry["path"] = event["path"]
            inputs.append(entry)
        frame_times = [(at - epoch0, duration) for at, duration in frames_epoch] if frames_epoch is not None else None
        result["inputs"] = interactions_from(inputs, changes, end, frame_times, decoded=decoded)
        if usable and any(entry["kind"] in USABLE_KINDS for entry in inputs):
            try:
                images = thumbnails(video)
            except RuntimeError as problem:
                images = None
                result["usable_page_note"] = f"usable page unmeasured: {problem}"
            if images is None:
                pass
            elif len(images) <= max(output_index):
                result["usable_page_note"] = f"usable page unmeasured: {len(images)} thumbnails decoded for {max(output_index) + 1} frames"
            else:
                kept_images = [images[k] for k in output_index]
                inside = [k for k, at in enumerate(times) if at <= covered]
                found = usable_page(result["inputs"], [times[k] for k in inside], [kept_images[k] for k in inside], end)
                for index, values in found.items():
                    result["inputs"][index].update(values)
                result["usable_page_rule"] = (f"each frame from the input on is compared with the settled page in the page's own area, between the top {USABLE_TOP_SHARE:.1%} "
                                              f"of the screen (the status bar) and the bottom {USABLE_BOTTOM_SHARE:.0%} (the bottom bar and the toasts above it, which the stills and every-input rows cover), "
                                              f"at {USABLE_SIZE[0]} x {USABLE_SIZE[1]} grey points. The page the input ends on is the last frame before the next input, and the page area must have held still "
                                              f"(no frame differing from the one before in {USABLE_POINTS_SHARE:.1%} of the points by more than {USABLE_LEVELS} grey levels) for {USABLE_QUIET_S:g} s before it, or the input "
                                              "has no usable time. The page is usable at the first frame from which every later frame up to that one is within the same margin of it, so a page that "
                                              "first shows something else (a blank, a placeholder, a stale page) is usable only from when the final page arrives. The final page must also be a page "
                                              f"with content: one flat colour never counts, and neither does a page with sharp detail (a step of more than {USABLE_EDGE_LEVELS} grey levels to the next point) "
                                              f"in under {USABLE_MIN_DETAIL:.0%} of its points, which is what a title-only card, a loading wash or a blank surface shows (round 1: placeholders "
                                              "and washes 0 to 2.3%, loaded pages 13 to 18%); page_detail gives each input's figure.")
    return result


def parse_gfxinfo(text):
    out = {}
    patterns = {
        "total_frames": r"Total frames rendered:\s*(\d+)",
        "janky_frames": r"Janky frames:\s*(\d+)",
        "janky_percent": r"Janky frames:\s*\d+\s*\(([0-9.]+)%\)",
        "p50_ms": r"50th percentile:\s*(\d+)ms",
        "p90_ms": r"90th percentile:\s*(\d+)ms",
        "p95_ms": r"95th percentile:\s*(\d+)ms",
        "p99_ms": r"99th percentile:\s*(\d+)ms",
        "missed_vsync": r"Number Missed Vsync:\s*(\d+)",
        "high_input_latency": r"Number High input latency:\s*(\d+)",
        "slow_ui_thread": r"Number Slow UI thread:\s*(\d+)",
        "slow_bitmap_uploads": r"Number Slow bitmap uploads:\s*(\d+)",
        "slow_draw_commands": r"Number Slow issue draw commands:\s*(\d+)",
        "frame_deadline_missed": r"Number Frame deadline missed:\s*(\d+)",
        "gpu_p50_ms": r"50th gpu percentile:\s*(\d+)ms",
        "gpu_p90_ms": r"90th gpu percentile:\s*(\d+)ms",
        "gpu_p99_ms": r"99th gpu percentile:\s*(\d+)ms",
    }
    head = text.split("Profile data in ms:")[0]
    if re.search(r"Total frames rendered:\s*0\b", head):
        return {"total_frames": 0, "note": "no frames were drawn in the window"}
    for key, pattern in patterns.items():
        match = re.search(pattern, head)
        if match:
            out[key] = float(match.group(1)) if "." in match.group(1) else int(match.group(1))
    histogram = re.search(r"^HISTOGRAM:(.*)$", head, re.M)
    if histogram:
        buckets = [(int(ms), int(count)) for ms, count in re.findall(r"(\d+)ms=(\d+)", histogram.group(1))]
        out["over_8_3_ms"] = sum(count for ms, count in buckets if ms >= 9)
        out["over_16_7_ms"] = sum(count for ms, count in buckets if ms >= 17)
        out["over_33_ms"] = sum(count for ms, count in buckets if ms >= 34)
    return out


def framestats_rows(text):
    rows = []
    for block in re.findall(r"---PROFILEDATA---\n(.*?)---PROFILEDATA---", text, re.S):
        lines = [line for line in block.strip().splitlines() if line.strip()]
        if not lines:
            continue
        header = lines[0].rstrip(",").split(",")
        try:
            flags = header.index("Flags")
            start = header.index("IntendedVsync")
            end = header.index("FrameCompleted")
        except ValueError:
            continue
        for row in lines[1:]:
            cells = row.rstrip(",").split(",")
            if len(cells) <= end or cells[flags] != "0":
                continue
            rows.append((int(cells[start]), (int(cells[end]) - int(cells[start])) / 1e6))
    return rows


def parse_framestats(text):
    return frame_stats([duration for _, duration in framestats_rows(text)])


class FramePoller:
    BUFFER = 120

    def __init__(self, android):
        self.android = android
        self.rows = {}
        self.polls = 0
        self.failed = 0
        self.gaps = 0
        self.newest = None
        self.stopping = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)

    def take(self, rows):
        if rows and self.newest is not None and len(rows) >= self.BUFFER - 2 and min(intended for intended, _ in rows) > self.newest:
            self.gaps += 1
        for intended, duration in rows:
            self.rows[intended] = duration
        if rows:
            self.newest = max(self.newest or 0, max(intended for intended, _ in rows))

    def loop(self):
        while not self.stopping.is_set():
            self.polls += 1
            try:
                self.take(framestats_rows(self.android.shell(f"dumpsys gfxinfo {ANDROID_PACKAGE} framestats", timeout=20)))
            except SystemExit:
                self.stopping.set()
                return
            except Exception:
                self.failed += 1
            self.stopping.wait(0.3)

    def coverage(self):
        return {"polls": self.polls, "failed_polls": self.failed, "possible_gaps": self.gaps,
                "meaning": "best effort: framestats keeps about 120 frames, so a poll that found a full buffer newer than everything already read may have missed frames between them; gfxinfo's window totals don't depend on polling"}

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *problem):
        self.stopping.set()
        self.thread.join(timeout=30)
        return False


def parse_pagelab(text):
    interactions = []
    times = []
    other = []
    for line in text.splitlines():
        found = re.search(r"PAGELAB (?![(:])", line)
        if not found:
            continue
        body = line[found.start():]
        perf = re.match(r"PAGELAB perf (.+?) (\d+)ms \| js (\d+) frames p50 ([0-9.]+) p90 ([0-9.]+) max ([0-9.]+) slow (\d+) \| (ui (\d+) frames p50 ([0-9.]+) p90 ([0-9.]+) max ([0-9.]+) slow (\d+)|ui unmeasured) \| renders (\d+)", body)
        if perf:
            entry = {"interaction": perf.group(1), "window_ms": int(perf.group(2)),
                     "js": {"frames": int(perf.group(3)), "p50_ms": float(perf.group(4)), "p90_ms": float(perf.group(5)), "max_ms": float(perf.group(6)), "slow": int(perf.group(7))},
                     "renders": int(perf.group(14))}
            if perf.group(9):
                entry["ui"] = {"frames": int(perf.group(9)), "p50_ms": float(perf.group(10)), "p90_ms": float(perf.group(11)), "max_ms": float(perf.group(12)), "slow": int(perf.group(13))}
            interactions.append(entry)
        elif body.startswith("PAGELAB time "):
            times.append(body[len("PAGELAB time "):])
        elif body.startswith("PAGELAB perf"):
            other.append(body)
        elif "deck shown" in body or "search" in body or "launch" in body.lower():
            other.append(body)
    return {"interactions": interactions, "timing_marks": times[:200], "lines": other[:200]}


def apk_package(apk):
    sdk = Path(os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT") or Path.home() / "Android/Sdk")
    tools = sorted((sdk / "build-tools").glob("*/aapt2"), key=lambda path: [int(part) if part.isdigit() else 0 for part in path.parent.name.split(".")])
    for tool in reversed(tools):
        try:
            found = run([str(tool), "dump", "packagename", str(apk)], timeout=60)
        except (OSError, subprocess.TimeoutExpired):
            continue
        if found.returncode == 0 and found.stdout.strip():
            return found.stdout.strip()
    return None


class Android:
    def __init__(self, label, serial):
        if serial in FORBIDDEN_SERIALS:
            raise SystemExit(f"phone {serial} is off limits for this harness")
        self.serial = serial
        self.out = OUT_ROOT / "android" / label
        self.out.mkdir(parents=True, exist_ok=True)
        self.paths = []
        self.refusal = None

    def identity(self):
        return f"Android phone {self.serial}"

    def host_sample(self):
        return linux_host_sample()

    def adb(self, *args, timeout=60, check=False):
        result = run([*self.adb_prefix(), *args], timeout=timeout, check=False)
        if result.returncode == 3 and "not your turn" in (result.stderr or ""):
            self.refusal = f"the shared phone refused adb: {result.stderr.strip()}; the harness stops rather than drive a phone it doesn't hold"
            raise SystemExit(self.refusal)
        if check and result.returncode != 0:
            raise RuntimeError(f"adb {' '.join(map(str, args))} failed {result.returncode}: {(result.stderr or '')[-600:]}")
        return result

    def adb_prefix(self):
        wrapper = os.environ.get("PERF_ADB")
        return shlex.split(wrapper) if wrapper else ["adb", "-s", self.serial]

    def shell(self, command, timeout=60):
        return self.adb("shell", command, timeout=timeout).stdout

    def prepare_device(self):
        state = self.adb("get-state").stdout.strip()
        if state != "device":
            raise SystemExit(f"phone {self.serial} is not attached ({state})")
        self.shell(f"mkdir -p {PHONE_TMP}")
        jar = Path(os.environ.get("PERF_TOUCH_JAR", "/tmp/perf-hillclimb-touch.jar"))
        if not jar.exists():
            env = dict(os.environ, ANDROID_HOME=os.environ.get("ANDROID_HOME", str(Path.home() / "Android/Sdk")))
            subprocess.run([str(ROOT / "apps/phone/test/phone-runs/touch-jar/build.sh"), str(jar)], check=True, env=env, timeout=300)
        self.adb("push", str(jar), f"{PHONE_TMP}/ardia-touch.jar", check=True)
        self.adb("reverse", f"tcp:{FIXTURE_PORT}", f"tcp:{FIXTURE_PORT}", check=True)
        self.lock_portrait()
        scale = self.shell("settings get global animator_duration_scale").strip()
        refresh = re.search(r"renderFrameRate ([0-9.]+)", self.shell("dumpsys display | grep -m1 renderFrameRate"))
        props = {key: self.shell(f"getprop {key}").strip() for key in ("ro.product.model", "ro.build.version.release", "ro.product.device")}
        return {"serial": self.serial, "animator_duration_scale": scale, "refresh_rate_hz": float(refresh.group(1)) if refresh else None, **props}

    def lock_portrait(self):
        for _ in range(10):
            self.shell("cmd window user-rotation lock 0")
            if "ROTATION_0" in self.shell("dumpsys window displays | grep -m1 -o 'mRotation=ROTATION_[0-9]*'"):
                return
            hold(0.5)
        raise RuntimeError("the phone stays out of portrait")

    def install(self, apk):
        package = apk_package(apk)
        if package is None:
            raise SystemExit(f"couldn't read {apk}'s package with any aapt2 in the Android SDK's build-tools, so it may not be "
                             f"{ANDROID_PACKAGE}, the lab app the harness measures. Install build-tools, or set ANDROID_HOME to an SDK that has them.")
        if package != ANDROID_PACKAGE:
            raise SystemExit(f"{apk} installs {package}, but the harness launches and measures {ANDROID_PACKAGE}. "
                             "Lab builds (corex-build's default) are com.ardia.browser.android.dev and take the ArdiaDemo launch; "
                             "a release or store build ignores ArdiaDemo and opens onboarding, so it can't be measured here.")
        log(f"installing {apk}")
        self.adb("install", "-r", "-d", str(apk), timeout=300, check=True)

    def launch(self, url=LONG_PAGE, extra=(), cold=True):
        args = ["am", "start", "-W"] + (["-S"] if cold else []) + ["-n", f"{ANDROID_PACKAGE}/{ANDROID_ACTIVITY}", "--ez", "ArdiaDemo", "true"]
        if url:
            args += ["--es", "BrowseOpen", url]
        args += list(extra)
        return self.shell(" ".join(shlex.quote(a) for a in args), timeout=60)

    def touch(self, steps, folder):
        lines = []
        for at, action, *args in steps:
            if action == "tap":
                x, y = ANDROID_LAYOUT[args[0]] if isinstance(args[0], str) else args[:2]
                lines.append(f"{int(at)} tap {x} {y}")
                self.paths.append({"scheduled_ms": int(at), "kind": "tap", "at": [x, y]})
            else:
                lines.append(f"{int(at)} swipe {' '.join(str(int(v)) for v in args)}")
                x1, y1, x2, y2, duration = (int(v) for v in args)
                self.paths.append({"scheduled_ms": int(at), "kind": "swipe", "from": [x1, y1], "to": [x2, y2], "duration_ms": duration})
        self.lock_portrait()
        schedule = folder / "touch-schedule.txt"
        schedule.write_text("\n".join(lines) + "\n")
        self.adb("push", str(schedule), f"{PHONE_TMP}/schedule.txt", check=True)
        span = max(int(step[0]) for step in steps) / 1000 + 30
        result = self.adb("shell", f"CLASSPATH={PHONE_TMP}/ardia-touch.jar app_process /system/bin agentd.ArdiaTouch {PHONE_TMP}/schedule.txt", timeout=span)
        (folder / "touch-output.txt").write_text(result.stdout + result.stderr)
        if "done" not in result.stdout:
            raise RuntimeError(f"touch jar failed: {(result.stdout + result.stderr)[-400:]}")

    def pid(self):
        return self.shell(f"pidof {ANDROID_PACKAGE}").strip().split(" ")[0]

    def cpu_ticks(self, pid=None):
        pid = pid or self.pid()
        if not pid:
            return None, None
        stat = self.shell(f"cat /proc/{pid}/stat").split()
        try:
            return pid, int(stat[13]) + int(stat[14])
        except (IndexError, ValueError):
            return pid, None

    def memory_tree(self):
        listing = self.shell("ps -A -o PID,NAME")
        members = []
        for line in listing.splitlines()[1:]:
            parts = line.split()
            if len(parts) < 2:
                continue
            pid, name = parts[0], parts[1]
            if name.startswith(ANDROID_PACKAGE) or ("webview" in name and "sandboxed_process" in name):
                text = self.shell(f"dumpsys meminfo {pid}", timeout=60)
                found = re.search(r"TOTAL PSS:\s*(\d+)", text) or re.search(r"^\s*TOTAL\s+(\d+)", text, re.M)
                if found:
                    members.append({"pid": int(pid), "name": name, "pss_mb": round(int(found.group(1)) / 1024, 1)})
        return {"unit": "MB", "measure": "PSS from dumpsys meminfo",
                "scope": "the app's processes plus every WebView renderer (sandboxed_process) running; the app is the only foreground WebView client during the run",
                "total_mb": round(sum(member["pss_mb"] for member in members), 1),
                "app_mb": round(sum(member["pss_mb"] for member in members if member["name"].startswith(ANDROID_PACKAGE)), 1),
                "app_pid": next((member["pid"] for member in members if member["name"] == ANDROID_PACKAGE), None), "processes": members}

    def clock_offset(self):
        tag = f"perfhc-clock-{time.time_ns()}"
        self.shell(f"log -t PERFHC {tag}")
        epoch = self.adb("logcat", "-d", "-v", "epoch", "-s", "PERFHC:I").stdout
        monotonic = self.adb("logcat", "-d", "-v", "monotonic", "-s", "PERFHC:I").stdout

        def stamp(text):
            for line in text.splitlines():
                if tag in line:
                    return float(line.split()[0])
            return None
        at_epoch, at_monotonic = stamp(epoch), stamp(monotonic)
        return at_epoch - at_monotonic if at_epoch is not None and at_monotonic is not None else None

    def window_inputs(self, logcat):
        inputs = []
        down = None
        for line in logcat.splitlines():
            fields = line.split()
            if not fields:
                continue
            try:
                at = float(fields[0])
            except ValueError:
                continue
            if "MIUIInput" in line and "publisher action=0x0," in line and f"{ANDROID_PACKAGE}/" in line:
                down = {"kind": "touch down", "epoch": at}
                inputs.append(down)
            elif "MIUIInput" in line and re.search(r"publisher action=0x(1|3),", line) and f"{ANDROID_PACKAGE}/" in line:
                if down is not None and "release_epoch" not in down:
                    down["release_epoch"] = at
                    if "action=0x3," in line:
                        down["released_by"] = "cancel"
            elif "START u0" in line and f"cmp={ANDROID_PACKAGE}/" in line:
                inputs.append({"kind": "launch", "epoch": at})
            else:
                typed = re.search(r"PAGELAB search local (\d+)", line)
                if typed:
                    inputs.append({"kind": "keystroke received by the app", "epoch": at - int(typed.group(1)) / 1000})
        inputs.sort(key=lambda event: event["epoch"])
        return inputs

    def start_recording(self, name):
        remote = f"/sdcard/perf-hillclimb-{name}.mp4"
        self.shell(f"rm -f {remote}")
        process = subprocess.Popen([*self.adb_prefix(), "shell", "screenrecord", "--bit-rate", "20000000", "--time-limit", "170", remote],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        hold(1.2)
        if process.poll() is not None:
            said = (process.stderr.read() or "").strip()
            if process.returncode == 3 and "not your turn" in said:
                self.refusal = f"the shared phone refused adb: {said}; the harness stops rather than drive a phone it doesn't hold"
                raise SystemExit(self.refusal)
            raise RuntimeError(f"screenrecord exited {process.returncode} before the window began: {said[-300:]}")
        return process, remote

    def stop_recording(self, handle, local):
        process, remote = handle
        still_recording = process.poll() is None
        self.shell("pkill -INT screenrecord")
        try:
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
        hold(1.0)
        partial = local.with_name(local.name + ".partial")
        partial.unlink(missing_ok=True)
        try:
            self.adb("pull", remote, str(partial), timeout=120, check=True)
            partial.replace(local)
        finally:
            partial.unlink(missing_ok=True)
            self.shell(f"rm -f {remote}")
        return still_recording

    def window(self, name, part, action, settle=1.2, launches=False, scheduled=True):
        folder = self.out / name
        folder.mkdir(parents=True, exist_ok=True)
        self.lock_portrait()
        self.adb("logcat", "-c")
        self.shell(f"dumpsys gfxinfo {ANDROID_PACKAGE} reset")
        offset = self.clock_offset()
        handle = None
        error = None
        (folder / f"{part}.mp4").unlink(missing_ok=True)
        result = {"part": part, "captured": time.strftime("%Y-%m-%dT%H:%M:%S"), "capture_id": uuid.uuid4().hex, "recording": f"{name}/{part}.mp4"}
        self.paths = []
        try:
            handle = self.start_recording(f"{name}-{part}")
            with FramePoller(self) as poller:
                pid_before, cpu_before = self.cpu_ticks()
                started = time.time()
                try:
                    action(folder)
                except Exception as problem:
                    error = f"{type(problem).__name__}: {problem}"
                hold(settle)
                elapsed = time.time() - started
                self.shell("log -t PERFHC window-end")
                pid_after, cpu_after = self.cpu_ticks()
            if self.refusal:
                raise SystemExit(f"{self.refusal} (refused during the window, while the frame poller read framestats)")
            if cpu_after is not None and cpu_before is not None and pid_before == pid_after:
                cpu_ms = (cpu_after - cpu_before) * 10
                cpu_scope = "the app process over the window"
            elif cpu_after is not None and launches:
                cpu_ms = cpu_after * 10
                cpu_scope = "the new app process from its launch inside the window to the window's end"
            else:
                cpu_ms, cpu_scope = None, "the app process changed during the window"
            result.update({"input_span_s": round(elapsed, 2), "app_cpu_ms": cpu_ms, "app_cpu_scope": cpu_scope,
                           "app_cpu_percent_of_one_core": round(cpu_ms / (elapsed * 10), 1) if cpu_ms is not None else None})
            gfx = self.shell(f"dumpsys gfxinfo {ANDROID_PACKAGE}", timeout=60)
            framestats = self.shell(f"dumpsys gfxinfo {ANDROID_PACKAGE} framestats", timeout=60)
            poller.take(framestats_rows(framestats))
            result["frame_timeline_coverage"] = poller.coverage()
            (folder / f"{part}-gfxinfo.txt").write_text(gfx)
            (folder / f"{part}-framestats.txt").write_text(framestats)
            result["gfxinfo"] = parse_gfxinfo(gfx)
            if offset is not None:
                timeline = sorted((intended / 1e9 + offset, duration) for intended, duration in poller.rows.items())
                (folder / f"{part}-frames.json").write_text(json.dumps({"clock": "epoch seconds on the phone (framestats IntendedVsync, CLOCK_MONOTONIC, moved to epoch through one logcat line read in both clocks)", "frames": timeline}))
                result["frame_timeline"] = f"{name}/{part}-frames.json"
                result["frame_timeline_frames"] = len(timeline)
                result["frames_whole_window"] = frame_stats([duration for _, duration in timeline])
        except Exception as problem:
            error = (error + "; " if error else "") + f"{type(problem).__name__}: {problem}"
        finally:
            if handle is None:
                result["recording"] = None
                result["recording_failed"] = True
                error = (error + "; " if error else "") + "the recording never started"
            if handle is not None:
                local = folder / f"{part}.mp4"
                local.unlink(missing_ok=True)
                try:
                    result["recorder_covered_window_end"] = self.stop_recording(handle, local)
                except Exception as problem:
                    error = (error + "; " if error else "") + f"recording stop or transfer failed: {problem}"
                    result["recording"] = None
                    result["recording_failed"] = True
        logcat = self.adb("logcat", "-d", "-v", "epoch", "-b", "all", timeout=90).stdout
        kept = "\n".join(line for line in logcat.splitlines() if any(key in line for key in ("PAGELAB", "MIUIInput", "START u0", "AndroidRuntime", "ReactNativeJS", "PERFHC")) and ("MIUIInput" not in line or f"{ANDROID_PACKAGE}/" in line))
        window_end = [float(line.split()[0]) for line in kept.splitlines() if "window-end" in line and line.split()[0].replace(".", "", 1).isdigit()]
        result["window_end_epoch"] = window_end[-1] if window_end else None
        (folder / f"{part}-logcat.txt").write_text(kept)
        result["pagelab"] = parse_pagelab(kept)
        result["inputs_epoch"] = self.window_inputs(kept)
        if scheduled:
            result["touch_paths"] = sorted(self.paths, key=lambda path: path["scheduled_ms"])
        result["error"] = error
        return result

    def ready_on_page(self, url=LONG_PAGE):
        self.lock_portrait()
        self.launch(url)
        hold(4.0)

    def window_log(self, name, part):
        path = self.out / name / f"{part.get('part')}-logcat.txt"
        return path.read_text(errors="replace") if path.exists() else ""

    def saw(self, marker, seconds):
        deadline = time.time() + seconds
        while time.time() < deadline:
            if marker in self.adb("logcat", "-d", "-b", "all", "-e", marker, timeout=30).stdout:
                return True
            hold(0.3)
        return False

    def open_deck(self):
        folder = self.out / "_setup"
        folder.mkdir(exist_ok=True)
        for attempt in range(1, 4):
            self.adb("logcat", "-c")
            self.touch([(0, "tap", "tabs")], folder)
            if self.saw("PAGELAB deck shown", 3.0):
                hold(1.0)
                return attempt
            hold(2.0)
        raise RuntimeError("the Tabs tap at ANDROID_LAYOUT['tabs'] didn't open the deck in 3 tries (no PAGELAB deck shown line), so the layout or the app's state isn't what the harness expects")

    def warm_up(self):
        self.ready_on_page()
        hold(HINT_SETTLE_S)
        attempt = self.open_deck()
        self.touch([(0, "tap", "focused_card")], self.out / "_setup")
        hold(1.5)
        log(f"warm-up done: one-time hints had {HINT_SETTLE_S:g} s to show and go, and the deck opened on Tabs tap {attempt}")

    def ready_in_deck(self):
        self.ready_on_page()
        self.open_deck()

    def scenario(self, name):
        layout = ANDROID_LAYOUT
        if name == "cold-start":
            parts = []
            for attempt in range(1, 4):
                self.shell(f"am force-stop {ANDROID_PACKAGE}")
                hold(2.0)
                launched = {}

                def act(folder, launched=launched):
                    launched["text"] = self.launch()
                    hold(4.0)
                part = self.window(name, f"run{attempt}", act, launches=True)
                part["am_start"] = am_start_fields(launched.get("text", ""))
                parts.append(part)
            return parts
        if name == "warm-start":
            self.ready_on_page()
            parts = []
            for attempt in range(1, 4):
                self.shell("am start -a android.intent.action.MAIN -c android.intent.category.HOME")
                hold(2.5)
                launched = {}

                def act(folder, launched=launched):
                    launched["text"] = self.shell(f"am start -W -n {ANDROID_PACKAGE}/{ANDROID_ACTIVITY}")
                    hold(2.5)
                part = self.window(name, f"run{attempt}", act)
                part["am_start"] = am_start_fields(launched.get("text", ""))
                parts.append(part)
            return parts
        if name == "idle-baseline":
            self.ready_on_page()
            hold(2.0)
            return [self.window(name, "main", lambda folder: hold(10.0), settle=0.0)]
        if name == "deck-open-close":
            self.ready_on_page()
            steps = []
            for i in range(5):
                steps += [(i * 3200, "tap", "tabs"), (i * 3200 + 1600, "tap", "focused_card")]
            return [self.window(name, "main", lambda folder: self.touch(steps, folder))]
        if name == "tab-switch":
            self.ready_on_page()
            x, y = layout["bar_centre"]
            steps = []
            for i in range(3):
                steps.append((i * 1600, "swipe", 300, y, 850, y, 220))
            for i in range(3):
                steps.append((4800 + i * 1600, "swipe", 850, y, 300, y, 220))
            return [self.window(name, "main", lambda folder: self.touch(steps, folder))]
        if name == "page-scroll":
            self.ready_on_page()
            steps = [(i * 1100, "swipe", 540, 1900, 540, 500, 110) for i in range(6)]
            steps += [(6600 + i * 1100, "swipe", 540, 600, 540, 2000, 110) for i in range(3)]
            return [self.window(name, "main", lambda folder: self.touch(steps, folder), settle=3.5)]
        if name == "url-bar-collapse-expand":
            self.ready_on_page()
            steps = []
            for i in range(4):
                steps += [(i * 3000, "swipe", 540, 1700, 540, 1150, 450), (i * 3000 + 1500, "swipe", 540, 1150, 540, 1550, 450)]
            return [self.window(name, "main", lambda folder: self.touch(steps, folder))]
        if name == "search-tray-type":
            self.ready_on_page()
            steps = []
            for i in range(4):
                steps += [(i * 3600, "tap", "new_tab"), (i * 3600 + 1800, "tap", "close_search")]
            part = self.window(name, "open-close", lambda folder: self.touch(steps, folder))
            part["note"] = "typing is the agentos runbook step (android-window search-tray-type typing); MIUI refuses shell key injection"
            return [part]
        if name == "settings-sheet-drag":
            self.ready_in_deck()
            gx, gy = layout["sheet_grab"]
            steps = []
            for i in range(3):
                steps += [(i * 4800, "tap", "deck_more"), (i * 4800 + 1000, "tap", "settings_row"), (i * 4800 + 2800, "swipe", gx, gy, gx, 2000, 350)]
            return [self.window(name, "main", lambda folder: self.touch(steps, folder))]
        if name == "bar-swipe-to-deck":
            self.ready_on_page()
            x, y = layout["bar_centre"]
            steps = []
            for i in range(4):
                steps += [(i * 3400, "swipe", x, y, x, 1300, 260), (i * 3400 + 1700, "tap", "focused_card")]
            return [self.window(name, "main", lambda folder: self.touch(steps, folder))]
        if name == "mini-player":
            return [{"part": "main", "skipped": "Android has no mini player at this commit; it is an iPhone feature (apps/phone/ARCHITECTURE.md, mini_player_* counts are iPhone only)"}]
        if name == "pinch-zoom":
            return [{"part": "main", "skipped": "two-finger input on the F4 is the agentos gesture runbook step (android-window pinch-zoom main)"}]
        raise SystemExit(f"unknown scenario {name}")


HINT_SETTLE_S = 6.0


def am_start_fields(text):
    fields = {}
    for key in ("LaunchState", "TotalTime", "WaitTime"):
        match = re.search(rf"{key}: (\S+)", text)
        if match:
            fields[key] = int(match.group(1)) if match.group(1).isdigit() else match.group(1)
    return fields


class IPhone:
    def __init__(self, label):
        self.agent = os.environ.get("AGENT_DEVICE")
        self.udid = os.environ.get("PERF_SIM_UDID")
        if not self.agent or not self.udid:
            raise SystemExit("set AGENT_DEVICE to the command T3's device_open returned and PERF_SIM_UDID to its simulator")
        self.out = OUT_ROOT / "ios" / label
        self.out.mkdir(parents=True, exist_ok=True)
        self.log_process = None
        self.window_inputs = None
        self.mac_offset = 0.0
        self.points = {}

    def identity(self):
        return f"iOS simulator {self.udid} in {SIM_SET or 'the default device set'} on {MAC_HOST}"

    def ad(self, *args, timeout=120):
        result = run([self.agent, *map(str, args)], timeout=timeout)
        if result.returncode != 0:
            raise RuntimeError(f"agent-device {' '.join(map(str, args))}: {(result.stdout + result.stderr)[-500:]}")
        return result.stdout

    def mac(self, command, timeout=120):
        return run(["ssh", MAC_HOST, "bash", "-lc", shlex.quote(command)], timeout=timeout)

    def prepare_device(self):
        self.mac("mkdir -p /tmp/perf-hillclimb-fixtures")
        run(["scp", "-q", "-r", f"{FIXTURES}/.", f"{MAC_HOST}:/tmp/perf-hillclimb-fixtures/"], timeout=300, check=True)
        self.mac(f"cd /tmp/perf-hillclimb-fixtures && (lsof -iTCP@127.0.0.1:{FIXTURE_PORT} -sTCP:LISTEN >/dev/null || (nohup python3 -m http.server {FIXTURE_PORT} --bind 127.0.0.1 >/tmp/perf-hillclimb-http.log 2>&1 &)); sleep 1")
        self.check_fixture(LONG_PAGE.replace("localhost", "127.0.0.1"))
        info = self.mac(f"{SIMCTL} list devices | grep {self.udid}").stdout.strip()
        if not info:
            raise SystemExit(f"no simulator {self.udid} in {SIM_SET or 'the default device set'} on {MAC_HOST}; check PERF_SIM_UDID and PERF_SIM_SET")
        return {"simulator": info, "udid": self.udid, "host": MAC_HOST,
                "warning": "iOS Simulator on a Mac: frame pacing, GPU cost (glass, blur), touch latency, thermal behaviour and launch on real storage do not carry over to an iPhone. Animation lengths and the app's own JavaScript and layout work do."}

    def check_fixture(self, url):
        expected = hashlib.sha1((FIXTURES / "long.html").read_bytes()).hexdigest()
        served = self.mac(f"curl -s --max-time 10 {shlex.quote(url)} | shasum | cut -c1-40").stdout.strip()
        if served != expected:
            raise SystemExit(f"{url} on {MAC_HOST} doesn't serve this checkout's fixtures/long.html (sha1 {served or 'none'}, expected {expected}); "
                             "stop whatever holds that address and port, or let the harness start its own server there")

    def install(self, app_path):
        log(f"installing {app_path} on {self.udid}")
        self.ad("install", IOS_BUNDLE, app_path, timeout=480)

    def mac_time(self):
        text = self.mac("python3 -c 'import time; print(repr(time.time()))'").stdout.strip()
        return float(text) - time.time()

    def launch(self, url=LONG_PAGE):
        args = ["open", IOS_BUNDLE, "--relaunch", "--launch-args", "-ArdiaDemo", "--launch-args", "YES"]
        if url:
            args += ["--launch-args", "-BrowseOpen", "--launch-args", url]
        started = time.time()
        self.note_input("launch", started)
        self.ad(*args, timeout=120)
        return round((time.time() - started) * 1000)

    def note_input(self, kind, corex_time, request_time=None):
        if self.window_inputs is not None:
            event = {"kind": kind, "epoch": corex_time + self.mac_offset}
            if request_time is not None:
                event["request_epoch"] = request_time + self.mac_offset
            self.window_inputs.append(event)

    def gesture(self, *args):
        requested = time.time()
        self.ad("gesture", *args)
        self.note_input("gesture", time.time(), requested)

    def app_pid(self):
        text = self.mac(f"pgrep -f '{self.udid}/data/Containers/Bundle/Application/[^ ]*[.]app/Ardia( |$)' | head -1").stdout.strip()
        return text or None

    def cpu_seconds(self, pid):
        if not pid:
            return None
        text = self.mac(f"ps -o time= -p {pid}").stdout.strip()
        match = re.match(r"(?:(\d+):)?(\d+):([0-9.]+)", text)
        if not match:
            return None
        hours = int(match.group(1) or 0)
        return hours * 3600 + int(match.group(2)) * 60 + float(match.group(3))

    def memory(self):
        script = (f"launchd=$(pgrep -f 'launchd_sim .*{self.udid}' | head -1); "
                  "ps -A -o pid=,ppid=,rss=,comm=")
        listing = self.mac(script + f"; echo LAUNCHD $(pgrep -f 'launchd_sim .*{self.udid}' | head -1)").stdout
        launchd = re.search(r"LAUNCHD (\d+)", listing)
        rows = []
        for line in listing.splitlines():
            parts = line.split(None, 3)
            if len(parts) == 4 and parts[0].isdigit():
                rows.append((int(parts[0]), int(parts[1]), int(parts[2]), parts[3]))
        children = {}
        for pid, ppid, rss, command in rows:
            children.setdefault(ppid, []).append((pid, rss, command))
        members = []
        excluded = []
        stack = [int(launchd.group(1))] if launchd else []
        while stack:
            parent = stack.pop()
            for pid, rss, command in children.get(parent, []):
                stack.append(pid)
                entry = {"pid": pid, "name": command.rsplit("/", 1)[-1], "rss_mb": round(rss / 1024, 1)}
                if "/data/Containers/Bundle/Application/" in command and IOS_APP_BINARY.search(command):
                    members.append({**entry, "role": "app"})
                elif "com.apple.WebKit" in command:
                    members.append({**entry, "role": "WebKit"})
                elif "/data/Containers/Bundle/Application/" in command:
                    excluded.append({**entry, "why": "test runner" if "Runner" in command or "xctest" in command.lower() else "app extension (widget)" if ".appex/" in command else "other bundle"})
        members.sort(key=lambda member: (member["role"] != "app", member["name"], member["pid"]))
        footprints = parse_footprints(self.mac(f"footprint {' '.join(str(member['pid']) for member in members)} 2>&1").stdout) if members else {}
        for member in members:
            member["footprint_mb"] = footprints.get(member["pid"])
        missing = [member["name"] for member in members if member["footprint_mb"] is None]
        result = {"unit": "MB", "measure": "phys_footprint from footprint on the Mac (what iOS's memory limit counts, compressed and swapped pages included, so the Mac's own memory pressure doesn't move it); rss_total_mb is ps RSS, kept as a secondary figure that falls when the Mac compresses or swaps",
                  "scope": "the Ardia app process and the simulator's WebKit processes (WebContent, Networking, GPU), which serve only Ardia here; agent-device's runner, test runners and the app's extensions (widgets) are listed under excluded and not counted",
                  "total_mb": round(sum(member["footprint_mb"] for member in members), 1) if members and not missing else None,
                  "app_mb": next((member["footprint_mb"] for member in members if member["role"] == "app"), None),
                  "rss_total_mb": round(sum(member["rss_mb"] for member in members), 1),
                  "app_pid": next((member["pid"] for member in members if member["role"] == "app"), None), "processes": members, "excluded": excluded}
        if missing:
            result["error"] = f"footprint gave no figure for {', '.join(missing)}, so the total is unmeasured"
        return result

    def host_sample(self):
        text = self.mac("sysctl -n vm.loadavg hw.ncpu; sysctl vm.swapusage; memory_pressure | tail -1; hostname -s; sysctl -n hw.model", timeout=60).stdout
        return {**parse_host_mac(text), "at": round(time.time(), 1)}

    def start_logs(self, path):
        command = f"{SIMCTL} spawn {self.udid} log stream --style compact --level info --predicate 'eventMessage CONTAINS \"PAGELAB\" OR eventMessage CONTAINS \"ARDIA build\"'"
        handle = open(path, "w")
        self.log_process = subprocess.Popen(["ssh", MAC_HOST, "bash", "-lc", shlex.quote(command)], stdout=handle, stderr=subprocess.STDOUT)
        hold(1.5)
        return handle

    def stop_logs(self, handle):
        if self.log_process:
            self.log_process.terminate()
            try:
                self.log_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.log_process.kill()
            self.mac(f"pkill -f 'spawn {self.udid} log stream' || true")
            self.log_process = None
        handle.close()

    def terminate_app(self):
        self.mac(f"{SIMCTL} terminate {self.udid} {IOS_BUNDLE} || true")

    def reset_status_bar(self):
        self.mac(f"{SIMCTL} status_bar {self.udid} override --time '9:41'")

    def frame_health(self):
        return None

    def flip_status_bar(self, clock_text):
        text = self.mac(f"python3 -c 'import time; print(repr(time.time()))'; {SIMCTL} status_bar {self.udid} override --time '{clock_text}'; python3 -c 'import time; print(repr(time.time()))'").stdout.split()
        values = [float(value) for value in text if re.match(r"^[0-9.]+$", value)]
        return (values[0] + values[-1]) / 2 if len(values) >= 2 else None

    def window(self, name, part, action, settle=1.2, launches=False):
        folder = self.out / name
        folder.mkdir(parents=True, exist_ok=True)
        video = folder / f"{part}.mp4"
        self.mac_offset = self.mac_time()
        self.reset_status_bar()
        result = {"part": part, "captured": time.strftime("%Y-%m-%dT%H:%M:%S"), "capture_id": uuid.uuid4().hex, "recording": f"{name}/{part}.mp4",
                  "physical_device": isinstance(self, IPhoneDevice)}
        error = None
        logs = None
        recording = False
        self.window_inputs = []
        video.unlink(missing_ok=True)
        video.with_name(f"{part}.gesture-telemetry.json").unlink(missing_ok=True)
        try:
            logs = self.start_logs(folder / f"{part}-log.txt")
            requested = time.time()
            self.ad("record", "start", str(video), "--scope", "device", "--hide-touches")
            result["record_start_epochs"] = [requested + self.mac_offset, time.time() + self.mac_offset]
            recording = True
            hold(2.0)
            first_flash = self.flip_status_bar("9:42")
            hold(1.0)
            result["sync_flashes_mac_epoch"] = [first_flash, self.flip_status_bar("9:43")]
            hold(0.5)
            pid = self.app_pid()
            cpu_before = self.cpu_seconds(pid)
            started = time.time()
            try:
                result.update(action(folder) or {})
            except Exception as problem:
                error = f"{type(problem).__name__}: {problem}"
            hold(settle)
            elapsed = time.time() - started
            result["window_end_epoch"] = time.time() + self.mac_offset
            health = self.frame_health()
            if health is not None:
                result["device_frame_health"] = health
            pid_after = self.app_pid()
            cpu_after = self.cpu_seconds(pid_after)
            if cpu_before is not None and cpu_after is not None and pid == pid_after:
                cpu_ms, scope = round((cpu_after - cpu_before) * 1000), "the app process over the window"
            elif cpu_after is not None and launches:
                cpu_ms, scope = round(cpu_after * 1000), "the new app process from its launch inside the window to the window's end"
            else:
                cpu_ms, scope = None, "the app process changed during the window"
            result.update({"input_span_s": round(elapsed, 2), "app_cpu_ms": cpu_ms, "app_cpu_scope": scope,
                           "app_cpu_percent_of_one_core": round(cpu_ms / (elapsed * 10), 1) if cpu_ms is not None else None,
                           "app_pid_before": pid, "app_pid_after": pid_after})
        except Exception as problem:
            error = (error + "; " if error else "") + f"{type(problem).__name__}: {problem}"
        finally:
            if not recording:
                result["recording"] = None
                result["recording_failed"] = True
                error = (error + "; " if error else "") + "the recording never started"
            if recording:
                try:
                    hold(0.3)
                    end_flash = self.flip_status_bar("9:44")
                    hold(0.7)
                    result["end_flashes_mac_epoch"] = [end_flash, self.flip_status_bar("9:45")]
                    hold(0.6)
                except Exception as problem:
                    error = (error + "; " if error else "") + f"end flash: {problem}"
                try:
                    stopped = json.loads(self.ad("record", "stop", "--json", timeout=240))
                    names = [artifact.get("fileName", "") for artifact in stopped.get("data", {}).get("artifacts", [])]
                    started_ms = next((re.search(r"recording-(\d{13})", n).group(1) for n in names if re.search(r"recording-(\d{13})", n)), None)
                    result["telemetry_base_mac_epoch"] = int(started_ms) / 1000 if started_ms else None
                except Exception as problem:
                    error = (error + "; " if error else "") + f"record stop: {problem}"
            hold(1.0)
            if logs is not None:
                self.stop_logs(logs)
        result["inputs_epoch"] = sorted(self.window_inputs, key=lambda event: event["epoch"])
        self.window_inputs = None
        text = (folder / f"{part}-log.txt").read_text(errors="replace") if (folder / f"{part}-log.txt").exists() else ""
        result["pagelab"] = parse_pagelab(text)
        result["error"] = error
        return result

    def ready_on_page(self, url=LONG_PAGE):
        self.launch(url)
        hold(3.0)
        self.dismiss_system_tips()

    def window_log(self, name, part):
        path = self.out / name / f"{part.get('part')}-log.txt"
        return path.read_text(errors="replace") if path.exists() else ""

    def warm_up(self):
        self.ready_on_page()
        before = self.app_pid()
        self.launch()
        hold(3.0)
        after = self.app_pid()
        if not before or not after or before == after:
            raise SystemExit(f"agent-device's relaunch didn't restart Ardia on {self.udid} (pid {before} before, {after} after), so AGENT_DEVICE drives a different "
                             "simulator from PERF_SIM_UDID (and PERF_SIM_SET); the harness would read logs, CPU, memory and status bar flashes from one and record another")
        hold(HINT_SETTLE_S)
        self.dismiss_system_tips()
        log(f"warm-up done: agent-device and PERF_SIM_UDID are the same simulator (relaunch moved Ardia from pid {before} to {after}), and one-time tips had {HINT_SETTLE_S:g} s to show")

    def dismiss_system_tips(self):
        for selector in ('role=button label="Continue"', 'label="Continue"'):
            try:
                self.ad("press", selector, timeout=30)
                hold(1.0)
                return True
            except Exception:
                continue
        return False

    def press(self, selector):
        requested = time.time()
        if selector in self.points:
            x, y = self.points[selector]
            self.ad("press", x, y)
            self.note_input("tap", time.time(), requested)
            return
        out = self.ad("press", selector)
        self.note_input("tap", time.time(), requested)
        found = re.search(r"\((\d+), (\d+)\)", out)
        if found:
            self.points[selector] = (int(found.group(1)), int(found.group(2)))

    def rehearse(self, *steps):
        for selector, pause in steps:
            self.press(selector)
            hold(pause)

    def scenario(self, name):
        tabs = 'role=button label="Tabs"'
        card = 'role=button label="Long Read"'
        new_tab = 'role=button label="New Tab"'
        if name == "cold-start":
            parts = []
            for attempt in range(1, 4):
                self.terminate_app()
                hold(2.0)
                part = self.window(name, f"run{attempt}", lambda folder: {"open_command_ms": self.launch()}, settle=4.0, launches=True)
                parts.append(part)
            return parts
        if name == "warm-start":
            self.ready_on_page()
            parts = []
            for attempt in range(1, 4):
                self.ad("open", "com.apple.Preferences")
                hold(2.5)

                def act(folder):
                    started = time.time()
                    self.note_input("resume", started)
                    self.ad("open", IOS_BUNDLE)
                    return {"open_command_ms": round((time.time() - started) * 1000)}
                part = self.window(name, f"run{attempt}", act, settle=2.0)
                part["backgrounded_by"] = "opening the Settings app, then Ardia again without relaunching it"
                part["resumed_same_process"] = part.get("app_pid_before") is not None and part.get("app_pid_before") == part.get("app_pid_after")
                parts.append(part)
            return parts
        if name == "idle-baseline":
            self.ready_on_page()
            hold(2.0)
            return [self.window(name, "main", lambda folder: hold(10.0), settle=0.0)]
        if name == "deck-open-close":
            self.ready_on_page()
            self.rehearse((tabs, 1.3), (card, 1.5))

            def act(folder):
                for _ in range(5):
                    self.press(tabs)
                    hold(3.0)
                    self.press(card)
                    hold(3.0)
            return [self.window(name, "main", act)]
        if name == "tab-switch":
            self.ready_on_page()

            def act(folder):
                for _ in range(3):
                    self.gesture("pan", 90, 829, 230, 0, 220)
                    hold(1.3)
                for _ in range(3):
                    self.gesture("pan", 320, 829, -230, 0, 220)
                    hold(1.3)
            return [self.window(name, "main", act)]
        if name == "page-scroll":
            self.ready_on_page()

            def act(folder):
                for _ in range(6):
                    self.gesture("fling", "up", 201, 600, 450)
                    hold(0.9)
                for _ in range(3):
                    self.gesture("fling", "down", 201, 300, 450)
                    hold(0.9)
            return [self.window(name, "main", act, settle=3.5)]
        if name == "url-bar-collapse-expand":
            self.ready_on_page()

            def act(folder):
                for _ in range(4):
                    self.gesture("pan", 201, 600, 0, -200, 450)
                    hold(1.0)
                    self.gesture("pan", 201, 400, 0, 150, 450)
                    hold(1.0)
            return [self.window(name, "main", act)]
        if name == "search-tray-type":
            self.ready_on_page()
            self.rehearse((new_tab, 1.2))
            self.dismiss_system_tips()
            self.ad("press", 201, 120)
            hold(1.2)

            def act(folder):
                for _ in range(3):
                    self.press(new_tab)
                    hold(1.2)
                    self.ad("type", "swift concurrency")
                    hold(1.0)
                    self.dismiss_system_tips()
                    requested = time.time()
                    self.ad("press", 201, 120)
                    self.note_input("tap", time.time(), requested)
                    hold(1.2)
            return [self.window(name, "main", act)]
        if name == "settings-sheet-drag":
            self.ready_on_page()
            self.press(tabs)
            hold(1.5)
            self.rehearse(('role=button label="More"', 0.9), ('label="Settings"', 1.6))
            self.gesture("pan", 201, 90, 0, 650, 350)
            hold(1.6)

            def act(folder):
                for _ in range(3):
                    self.press('role=button label="More"')
                    hold(0.9)
                    self.press('label="Settings"')
                    hold(1.6)
                    self.gesture("pan", 201, 90, 0, 650, 350)
                    hold(1.6)
            return [self.window(name, "main", act)]
        if name == "bar-swipe-to-deck":
            self.ready_on_page()
            self.rehearse((tabs, 1.3), (card, 1.5))

            def act(folder):
                for _ in range(4):
                    self.gesture("pan", 177, 829, 0, -380, 260)
                    hold(3.0)
                    self.press(card)
                    hold(3.0)
            return [self.window(name, "main", act)]
        if name == "mini-player":
            ensure_video_fixture(FIXTURES)
            run(["scp", "-q", str(FIXTURES / "silent-clip.mp4"), f"{MAC_HOST}:/tmp/perf-hillclimb-fixtures/silent-clip.mp4"], timeout=120)
            self.ready_on_page(VIDEO_PAGE)
            self.press('label="Play"')
            hold(2.0)
            self.rehearse((tabs, 1.2), ('role=button label="Sintra - Wikipedia"', 2.5), ('role=button label="Now playing: Perf Video"', 2.0))

            def act(folder):
                self.press(tabs)
                hold(1.2)
                self.press('role=button label="Sintra - Wikipedia"')
                hold(2.5)
                shown = self.ad("snapshot", "-i")
                found = "Now playing: Perf Video" in shown
                self.press('role=button label="Now playing: Perf Video"')
                hold(1.5)
                return {"mini_player_seen_in_snapshot": found, "returned_by": "a tap on the mini player"}
            return [self.window(name, "main", act)]
        if name == "pinch-zoom":
            self.ready_on_page()

            def act(folder):
                for _ in range(2):
                    self.gesture("pinch", "2.0", 201, 450)
                    hold(1.2)
                    self.gesture("pinch", "0.5", 201, 450)
                    hold(1.2)
            return [self.window(name, "main", act)]
        raise SystemExit(f"unknown scenario {name}")


class IPhoneDevice(IPhone):
    def __init__(self, label, udid):
        os.environ["PERF_SIM_UDID"] = udid
        super().__init__(label)
        self.page_host = None

    def devicectl(self, args, timeout=120):
        handle = f"/tmp/perfhc-devicectl-{uuid.uuid4().hex}.json"
        result = self.mac(f"xcrun devicectl {args} --device {self.udid} --json-output {handle} >/dev/null 2>&1; cat {handle}; rm -f {handle}", timeout=timeout)
        try:
            return json.loads(result.stdout or "{}")
        except ValueError:
            return {}

    def prepare_device(self):
        info = self.devicectl("device info details")
        if info.get("error") or not (info.get("result") or {}).get("deviceProperties"):
            reason = (((info.get("error") or {}).get("userInfo") or {}).get("NSLocalizedDescription") or {}).get("string", "no answer")
            raise SystemExit(f"devicectl on {MAC_HOST} doesn't see the iPhone {self.udid} ({reason}); connect, unlock and trust it, with Developer Mode on")
        self.page_host = self.mac("ipconfig getifaddr en0 || ipconfig getifaddr en1").stdout.strip()
        if not re.match(r"^\d+\.\d+\.\d+\.\d+$", self.page_host):
            raise SystemExit(f"couldn't find {MAC_HOST}'s LAN address for the phone to load the fixture pages from")
        self.mac("mkdir -p /tmp/perf-hillclimb-fixtures")
        run(["scp", "-q", "-r", f"{FIXTURES}/.", f"{MAC_HOST}:/tmp/perf-hillclimb-fixtures/"], timeout=300, check=True)
        self.mac(f"cd /tmp/perf-hillclimb-fixtures && (lsof -iTCP@{self.page_host}:{DEVICE_FIXTURE_PORT} -sTCP:LISTEN >/dev/null || (nohup python3 -m http.server {DEVICE_FIXTURE_PORT} --bind {self.page_host} >/tmp/perf-hillclimb-http-device.log 2>&1 &)); sleep 1")
        self.check_fixture(self.page(LONG_PAGE))
        return {"physical_iphone": self.udid, "host": MAC_HOST, "details": (info.get("result") or {}).get("deviceProperties"),
                "warning": "a physical iPhone: frame health comes from agent-device's perf frames on the device; the recording is placed on the Mac's clock by agent-device's recording start and checked by its own tap and gesture stamps, since a device has no status bar override for sync flashes"}

    def identity(self):
        return f"physical iPhone {self.udid} on {MAC_HOST}"

    def page(self, url):
        return url.replace(f"http://localhost:{FIXTURE_PORT}", f"http://{self.page_host}:{DEVICE_FIXTURE_PORT}") if self.page_host else url

    def launch(self, url=LONG_PAGE):
        return super().launch(self.page(url) if url else url)

    def processes(self):
        listing = (self.devicectl("device info processes").get("result") or {}).get("runningProcesses") or []
        return [entry for entry in listing if str(entry.get("executable", "")).rstrip("/").endswith(".app/Ardia")]

    def app_pid(self):
        found = self.processes()
        return str(found[0].get("processIdentifier")) if found else None

    def cpu_seconds(self, pid):
        return None

    def terminate_app(self):
        pid = self.app_pid()
        if pid:
            self.devicectl(f"device process terminate --pid {pid}")

    def reset_status_bar(self):
        return None

    def flip_status_bar(self, clock_text):
        return None

    def frame_health(self):
        try:
            return json.loads(self.ad("perf", "frames", "--json"))
        except Exception as problem:
            return {"error": f"{type(problem).__name__}: {problem}"[:300]}

    def memory(self):
        try:
            sample = json.loads(self.ad("perf", "memory", "sample", "--json"))
        except Exception as problem:
            return {"unit": "MB", "error": f"agent-device perf memory sample: {problem}"[:300]}
        data = sample.get("data", sample)
        footprint = next((data.get(key) for key in ("physFootprintMb", "footprintMb", "residentMb", "rssMb") if isinstance(data.get(key), (int, float))), None)
        return {"unit": "MB", "measure": "agent-device perf memory sample on the device", "scope": "the Ardia process on the iPhone (WebKit's processes aren't sampled)",
                "total_mb": footprint, "app_mb": footprint, "app_pid": self.app_pid(), "processes": [], "raw": data}

    def start_logs(self, path):
        handle = open(path, "w")
        return handle

    def stop_logs(self, handle):
        handle.close()

    def warm_up(self):
        self.ready_on_page()
        before = self.app_pid()
        self.launch()
        hold(3.0)
        after = self.app_pid()
        if not before or not after or before == after:
            raise SystemExit(f"agent-device's relaunch didn't restart Ardia on the iPhone {self.udid} (pid {before} before, {after} after), so AGENT_DEVICE drives another device")
        hold(HINT_SETTLE_S)
        self.dismiss_system_tips()
        log("warm-up done on the physical iPhone")


def git_commit():
    result = run(["git", "-C", str(ROOT), "rev-parse", "HEAD"])
    return result.stdout.strip() or None


ANALYSIS_VERSION = 14
FRAME_RATE = {"android": 120, "ios": 30}
IOS_STATUS_CLOCK = "iw*0.32:ih*0.045:iw*0.04:ih*0.004"
IOS_POINTS = (402, 874)
IOS_STILL_LEVELS = 6
IOS_MOVED_POINTS = 16
IOS_TAP_MOTION_WITHIN = 1.0
IOS_CLOCK_SIZE = (96, 30)
IOS_CLOCK_LEVELS = 40
IOS_CLOCK_FLIP_POINTS = 8
IOS_ALIGN_TOLERANCE = 0.25
IOS_CLOCK_FLIP_SPREAD = 0.1
IOS_FLASH_RESIDUAL = 0.15
IOS_DRIFT_MIN_SPAN = 5.0
IOS_MAX_DRIFT = 1.0


def summarize_interactions(interactions):
    grouped = {}
    for entry in interactions:
        grouped.setdefault(entry["interaction"], []).append(entry)
    out = {}
    for name, entries in grouped.items():
        ui = [e["ui"] for e in entries if "ui" in e and e["ui"]["frames"] > 0]
        out[name] = {
            "count": len(entries),
            "ui_samples": "none: the probe started before the app's UI-thread recorder existed" if not ui else sum(u["frames"] for u in ui),
            "ui_p50_ms_median": round(statistics.median(u["p50_ms"] for u in ui), 2) if ui else None,
            "ui_p90_ms_median": round(statistics.median(u["p90_ms"] for u in ui), 2) if ui else None,
            "ui_p90_ms_worst": max((u["p90_ms"] for u in ui), default=None),
            "ui_max_ms_worst": max((u["max_ms"] for u in ui), default=None),
            "ui_slow_frames_total": sum(u["slow"] for u in ui) if ui else None,
            "js_p90_ms_median": round(statistics.median(e["js"]["p90_ms"] for e in entries), 2),
            "js_max_ms_worst": max(e["js"]["max_ms"] for e in entries),
            "renders_median": statistics.median(e["renders"] for e in entries),
        }
    return out


def recording_created_epoch(video):
    info = run(["ffmpeg", "-hide_banner", "-i", str(video)], timeout=60).stderr
    found = re.search(r"creation_time\s*:\s*(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)", info)
    if not found:
        return None
    return calendar.timegm(time.strptime(found.group(1), "%Y-%m-%dT%H:%M:%S"))


def clock_flips(clock):
    flips = []
    last_change = None
    for index in range(1, len(clock)):
        if clock[index][0] < clock[index - 1][0]:
            last_change = None
        if (clock[index][2] or 0) >= IOS_CLOCK_FLIP_POINTS:
            if last_change is None or clock[index][0] - last_change > IOS_CLOCK_FLIP_SPREAD:
                flips.append(index)
            last_change = clock[index][0]
    return flips


def place_run(points):
    offsets = [(pts, mac - pts) for pts, mac in points]
    if len(offsets) == 1:
        return offsets[0][1], 0.0, 0.0
    times = [pts for pts, _ in offsets]
    if max(times) - min(times) >= IOS_DRIFT_MIN_SPAN:
        mean_t = statistics.mean(times)
        mean_o = statistics.mean(value for _, value in offsets)
        rate = sum((t - mean_t) * (value - mean_o) for t, value in offsets) / sum((t - mean_t) ** 2 for t in times)
        base = mean_o - rate * mean_t
    else:
        rate = 0.0
        base = statistics.mean(value for _, value in offsets)
    residual = max(abs(value - (base + rate * t)) for t, value in offsets)
    return base, rate, residual


def placed_at(placement, pts):
    base, rate = placement
    return pts + base + rate * pts


def close_seams(runs, placements):
    notes = []
    placed = dict(placements)
    for (before, _, before_last), (after, after_first, _) in zip(runs, runs[1:]):
        seam = placed_at(placed[after], after_first) - placed_at(placed[before], before_last)
        if seam < -IOS_ALIGN_TOLERANCE:
            raise ValueError(f"the flashes would lay the run starting at {after_first:.3f} s {-seam * 1000:.0f} ms over the run before it, beyond the {IOS_ALIGN_TOLERANCE * 1000:.0f} ms they allow")
        if seam < 0.001:
            base, rate = placed[after]
            placed[after] = (base + 0.001 - seam, rate)
            notes.append(f"the run starting at {after_first:.3f} s overlapped the one before by {-seam * 1000:.0f} ms, within the flashes' own uncertainty, so it starts 1 ms after it")
    return placed, notes


def ios_timeline(video, part, telemetry):
    start_mac = part.get("sync_flashes_mac_epoch")
    end_mac = part.get("end_flashes_mac_epoch")
    rows, container = frame_rows(video, size=IOS_POINTS, levels=IOS_STILL_LEVELS)
    if not rows:
        return {"error": "no frames decoded"}
    clock, _ = frame_rows(video, crop=IOS_STATUS_CLOCK, size=IOS_CLOCK_SIZE, levels=IOS_CLOCK_LEVELS)
    segment_of = []
    starts = []
    for index in range(len(rows)):
        if index == 0 or rows[index][0] < rows[index - 1][0]:
            starts.append(index)
        segment_of.append(len(starts) - 1)
    bounds = [(first, (starts[number + 1] if number + 1 < len(starts) else len(rows)) - 1) for number, first in enumerate(starts)]
    alignment = {"rule": ("the recorder writes frames in the order they were shown but sometimes restarts their timestamps; each run of rising timestamps is placed on the Mac's clock "
                          "by the status bar flashes it holds (9:42 and 9:43 just before the first input, 9:44 and 9:45 just after the last), two flashes in one run must agree, "
                          "and a run holding inputs but no flash leaves the part untimed"),
                 "runs": [{"frames": f"{first}-{last}", "pts_s": [round(rows[first][0], 3), round(rows[last][0], 3)]} for first, last in bounds],
                 "tolerance_ms": round(IOS_ALIGN_TOLERANCE * 1000)}

    def refused(reason):
        alignment.update({"verdict": "refused", "reason": reason})
        kept = [index for index in range(len(rows)) if rows[index][0] >= 0]
        return {"frames": [(rows[k][0], rows[k][1]) for k in kept], "moved": [rows[k][2] for k in kept], "output_index": kept,
                "epochs": None, "container": container, "alignment": alignment}

    if part.get("physical_device"):
        return device_timeline(rows, container, starts, part, telemetry, alignment, refused)
    if len(clock) != len(rows) or any(abs(a[0] - b[0]) > 0.0005 for a, b in zip(rows, clock)):
        return refused(f"the status bar pass and the screen pass decoded different frames ({len(clock)} and {len(rows)})")
    if not start_mac or len(start_mac) < 2 or None in start_mac:
        return refused("no pair of start flashes was recorded")
    has_end = bool(end_mac) and len(end_mac) == 2 and None not in end_mac
    flips = clock_flips(clock)
    needed = 4 if has_end else 2
    if len(flips) < needed:
        return refused(f"the status bar clock changed {len(flips)} times in the recording, fewer than the {needed} flashes the harness made")
    anchors = [(flips[0], start_mac[0], "9:42"), (flips[1], start_mac[1], "9:43")]
    if has_end:
        anchors += [(flips[-2], end_mac[0], "9:44"), (flips[-1], end_mac[1], "9:45")]
    alignment["flashes"] = [{"clock": text, "frame": index, "pts_s": round(rows[index][0], 3), "mac_epoch": round(mac, 3), "run": segment_of[index]} for index, mac, text in anchors]
    by_run = {}
    for index, mac, text in anchors:
        by_run.setdefault(segment_of[index], []).append((rows[index][0], mac, text))
    offsets = {}
    drifts = []
    worst_residual = 0.0
    for run, found in by_run.items():
        base, rate, residual = place_run([(pts, mac) for pts, mac, _ in found])
        names = " and ".join(text for _, _, text in found)
        span = max(pts for pts, _, _ in found) - min(pts for pts, _, _ in found)
        if residual > IOS_FLASH_RESIDUAL:
            return refused(f"the {names} flashes in one run of timestamps don't fit one clock: the furthest is {residual * 1000:.0f} ms off, beyond the {IOS_FLASH_RESIDUAL * 1000:.0f} ms a flash's drawing allows")
        if abs(rate) * span > IOS_MAX_DRIFT:
            return refused(f"the {names} flashes in one run of timestamps put {abs(rate) * span * 1000:.0f} ms of drift on its {span:.1f} s, beyond the {IOS_MAX_DRIFT * 1000:.0f} ms allowed")
        if rate:
            drifts.append(f"{rate * span * 1000:+.0f} ms over {span:.1f} s")
        worst_residual = max(worst_residual, residual)
        offsets[run] = (base, rate)
    first_run = segment_of[flips[0]]
    last_run = segment_of[anchors[-1][0]] if has_end else len(bounds) - 1
    for run in range(first_run, last_run + 1):
        if run not in offsets:
            if has_end:
                return refused(f"the frame timestamps restart at frame {bounds[run][0]} between the flashes, and that run holds no flash to place it")
            return refused(f"the frame timestamps step back from {rows[bounds[run][0] - 1][0]:.3f} to {rows[bounds[run][0]][0]:.3f} s after the start flash, and this capture has no end flash to place what follows")
    kept_runs = list(range(first_run, last_run + 1))
    try:
        offsets, seams = close_seams([(run, rows[bounds[run][0]][0], rows[bounds[run][1]][0]) for run in kept_runs], offsets)
    except ValueError as problem:
        return refused(str(problem))
    if seams:
        alignment["seams"] = seams
    agreeing = [run for run in kept_runs if len(by_run.get(run, [])) >= 2]
    single = [run for run in kept_runs if len(by_run.get(run, [])) == 1]
    restarts = len(kept_runs) - 1
    alignment["proof"] = ("; ".join(filter(None, [
        f"{len(agreeing)} run(s) hold two or more flashes, every one within {worst_residual * 1000:.0f} ms of its run's clock" if agreeing else None,
        f"the recorder's clock drifts from the Mac's by {', '.join(drifts)} between the start and end flashes, and each frame's time is corrected for it" if drifts else None,
        f"{len(single)} run(s) are placed by one flash each" if single else None,
        f"the timestamps restart {restarts} time(s) between the first and last flash, and each run is placed on its own" if restarts else "the timestamps never restart between the flashes",
        None if has_end else "this capture has no end flash, so nothing checks the timeline after the last start flash but agent-device's tap stamps"])))
    kept = [index for run in kept_runs for index in range(bounds[run][0], bounds[run][1] + 1)]
    if first_run:
        alignment["frames_before_the_first_flash_dropped"] = bounds[first_run][0]
    if last_run < len(bounds) - 1:
        alignment["frames_after_the_last_flash_dropped"] = len(rows) - bounds[last_run][1] - 1
    epochs = [placed_at(offsets[segment_of[k]], rows[k][0]) for k in kept]
    moved = [rows[k][2] for k in kept]
    moved[0] = None
    base = part.get("telemetry_base_mac_epoch") or (placed_at(offsets[0], 0.0) if 0 in offsets else None)
    marks = [base + event["tMs"] / 1000 for event in telemetry_events(telemetry) if event.get("kind") == "tap"] if base and not has_end else []
    changed = [epochs[k] for k in range(1, len(kept)) if (moved[k] or 0) >= IOS_MOVED_POINTS]
    unmatched = [mark for mark in marks if not any(mark <= at < mark + IOS_TAP_MOTION_WITHIN for at in changed)]
    if unmatched:
        return refused(f"{len(unmatched)} of {len(marks)} taps have no changed frame within {IOS_TAP_MOTION_WITHIN:g} s after agent-device's stamp for them "
                       f"(the first {unmatched[0] - epochs[0]:.3f} s into the kept recording), where an aligned recording shows each tap's motion a few hundred ms after it")
    taps = [event for event in telemetry_events(telemetry) if event.get("kind") == "tap"]
    alignment["tap_stamps"] = (f"each of the {len(marks)} taps agent-device stamped has a changed frame within {IOS_TAP_MOTION_WITHIN:g} s after the stamp" if marks
                               else "not used: flashes at both ends place this recording, and agent-device's own start (its stamps' zero) sits 0.3 to 0.8 s from the recording's first frame, too loose to check it" if has_end and taps
                               else "agent-device's tap stamps can't be placed (no recording start in the telemetry file's name and no flash in the first run), so they don't check this part" if taps
                               else "no taps in this part, so agent-device's stamps don't check it")
    alignment["verdict"] = "proven"
    first = epochs[0]
    pick = "+".join(f"between(n\\,{bounds[run][0]}\\,{bounds[run][1]})" for run in kept_runs)
    shift = "0"
    for run in reversed(kept_runs):
        shift = f"if(between(N\\,{bounds[run][0]}\\,{bounds[run][1]})\\,{offsets[run][0] - first:.6f}+{offsets[run][1]:.9f}*T\\,{shift})"
    retime = f"setpts='(T+{shift})/TB',select='{pick}'"
    return {"frames": [(rows[k][0], rows[k][1]) for k in kept], "moved": moved, "output_index": kept, "epochs": epochs, "container": container,
            "alignment": alignment, "retime": retime, "cut_epoch": end_mac[0] if has_end else None}


def device_timeline(rows, container, starts, part, telemetry, alignment, refused):
    base = part.get("telemetry_base_mac_epoch")
    if not base:
        return refused("agent-device's telemetry file name gives no recording start, and a physical iPhone has no status bar flashes to place the recording")
    if len(starts) > 1:
        return refused(f"the frame timestamps restart {len(starts) - 1} time(s), and a physical iPhone has no flashes to place each run")
    epochs = [row[0] + base for row in rows]
    moved = [row[2] for row in rows]
    moved[0] = None
    marks = [base + event["tMs"] / 1000 for event in telemetry_events(telemetry)]
    if not marks:
        return refused("agent-device stamped no taps or gestures in this part, so nothing checks where its recording start puts the recording")
    changed = [epochs[k] for k in range(1, len(rows)) if (moved[k] or 0) >= IOS_MOVED_POINTS]
    unmatched = [mark for mark in marks if not any(mark <= at < mark + IOS_TAP_MOTION_WITHIN for at in changed)]
    if unmatched:
        return refused(f"{len(unmatched)} of {len(marks)} taps and gestures agent-device stamped have no changed frame within {IOS_TAP_MOTION_WITHIN:g} s after the stamp")
    alignment.update({"verdict": "proven", "proof": f"agent-device's recording start places the recording, and each of its {len(marks)} tap and gesture stamps has a changed frame within {IOS_TAP_MOTION_WITHIN:g} s after it"})
    first = epochs[0]
    return {"frames": [(row[0], row[1]) for row in rows], "moved": moved, "output_index": list(range(len(rows))), "epochs": epochs, "container": container,
            "alignment": alignment, "retime": f"setpts='(T+{base - first:.6f})/TB'", "cut_epoch": None}


def telemetry_events(telemetry_path):
    try:
        events = json.loads(telemetry_path.read_text()).get("events")
    except (OSError, ValueError, AttributeError):
        return []
    if not isinstance(events, list):
        return []
    return [event for event in events if isinstance(event, dict) and isinstance(event.get("tMs"), (int, float))]


def file_sha1(path):
    try:
        return hashlib.sha1(path.read_bytes()).hexdigest()
    except FileNotFoundError:
        return None
    except OSError as problem:
        return f"unreadable: {type(problem).__name__}"


def place_gestures(part, telemetry_path):
    noted = part.get("inputs_epoch") or []
    kept = [event for event in noted if event["kind"] in ("tap", "launch", "resume")]
    calls = [event for event in noted if event["kind"] == "gesture"]
    stored = [event for event in noted if event["kind"] not in ("tap", "launch", "resume", "gesture")]
    events = telemetry_events(telemetry_path)
    swipes = [event for event in events if event.get("kind") != "tap"]
    base = part.get("telemetry_base_mac_epoch")
    paired = bool(calls) and len(swipes) == len(calls)
    earliest = latest = None
    if not base:
        taps = [event for event in events if event.get("kind") == "tap"]
        pressed = [event for event in kept if event["kind"] == "tap" and "request_epoch" in event]
        pairs = (list(zip(taps, pressed)) if len(taps) == len(pressed) else []) + (list(zip(swipes, calls)) if paired else [])
        bounds = [(call["request_epoch"] - event["tMs"] / 1000, call["epoch"] - event["tMs"] / 1000) for event, call in pairs]
        bounds += [tuple(part["record_start_epochs"])] if part.get("record_start_epochs") else []
        if bounds and max(low for low, _ in bounds) <= min(high for _, high in bounds):
            earliest, latest = max(low for low, _ in bounds), min(high for _, high in bounds)
            sources = [f"{len(pairs)} telemetry {'inputs' if len(pairs) != 1 else 'input'} inside {'their calls' if len(pairs) != 1 else 'its call'}"] if pairs else []
            sources += ["the record start call"] if part.get("record_start_epochs") else []
    if calls and not paired:
        placed = calls
        how = f"agent-device's telemetry has {len(swipes)} gestures for {len(calls)} gesture calls, so each gesture is bounded by its own call's request and return"
    elif base:
        placed = stored or [{"kind": event.get("kind", "gesture"), "epoch": base + event["tMs"] / 1000,
                             **({"release_epoch": base + (event["tMs"] + event["durationMs"]) / 1000} if isinstance(event.get("durationMs"), (int, float)) else {})} for event in swipes]
        how = "at agent-device's gesture telemetry time, counted from the recording start in the telemetry file's name"
    elif earliest is not None:
        placed = [{"kind": event.get("kind", "gesture"), "request_epoch": earliest + event["tMs"] / 1000, "epoch": latest + event["tMs"] / 1000} for event in swipes]
        how = (f"the telemetry file's name gives no recording start, so {' and '.join(sources)} bound it to a {round((latest - earliest) * 1000)} ms span, "
               "and each gesture is bounded by that span like a tap")
    else:
        placed = calls
        how = "the telemetry couldn't be placed on the Mac's clock, so each gesture is bounded by its own call's request and return"
    unplaced = max(len(swipes), len(calls), len(stored)) - len(placed)
    note = f"{unplaced} gesture{'s' if unplaced != 1 else ''} left out: nothing places {'them' if unplaced != 1 else 'it'} on the Mac's clock" if unplaced > 0 else None
    return sorted(kept + placed, key=lambda event: event["epoch"]), how if placed else None, note


def analyse_part(platform, out, name, part):
    video = out / part["recording"]
    frames_dir = out / "frames" / name / part["part"]
    walls = None
    frames_epoch = None
    ios = None
    window_end_epoch = part.get("window_end_epoch") if part.get("recorder_covered_window_end", True) else None
    inputs_epoch, gestures_placed, gestures_unplaced = part.get("inputs_epoch"), None, None
    telemetry = video.with_name(f"{video.stem}.gesture-telemetry.json")
    extra = {}
    if platform == "android" and video.exists():
        try:
            walls = screenrecord_walls(video)
        except (struct.error, ValueError) as problem:
            walls = None
            part["clock_error"] = f"screenrecord frame stamps unreadable: {problem}"
        if walls is None:
            walls = []
        timeline = out / part.get("frame_timeline", "missing")
        if timeline.exists():
            frames_epoch = json.loads(timeline.read_text())["frames"]
        part["clock"] = "phone epoch: screenrecord frame stamps, MIUIInput down and up lines, START lines, framestats moved to epoch"
        inputs_epoch, extra["touch_paths"] = attach_paths(inputs_epoch, part.get("touch_paths"))
    if platform == "ios" and video.exists():
        ios = ios_timeline(video, part, telemetry)
        placed_by = ("agent-device's recording start, checked by its own tap and gesture stamps (a physical iPhone has no status bar flashes)" if part.get("physical_device")
                     else "status bar flashes at both ends of the recording")
        part["clock"] = f"Mac epoch: {placed_by} (recording_analysis.alignment); a tap is bounded by the press request and its return, gestures as gesture_placement says, launches and resumes by the harness's own calls, keystrokes by the app's receipt of them"
        inputs_epoch, gestures_placed, gestures_unplaced = place_gestures(part, telemetry)
        keys, extra["keystrokes"] = ios_keystrokes(out / name / f"{part['part']}-log.txt")
        inputs_epoch = sorted(inputs_epoch + keys, key=lambda event: event["epoch"])
    analysis = recording_analysis(video, frames_dir, FRAME_RATE[platform], walls=walls, inputs_epoch=inputs_epoch,
                                  frames_epoch=frames_epoch, window_end_epoch=window_end_epoch, ios=ios, usable=name in USABLE_SCENARIOS)
    analysis["gesture_telemetry_sha1"] = file_sha1(telemetry)
    if gestures_placed:
        analysis["gesture_placement"] = gestures_placed
    if gestures_unplaced:
        analysis["gestures_unplaced"] = gestures_unplaced
    for key, value in extra.items():
        if value:
            analysis[key] = value
    analysis["analysis_version"] = ANALYSIS_VERSION
    analysis["capture_id"] = part.get("capture_id")
    part["recording_analysis"] = analysis
    part["frames"] = f"frames/{name}/{part['part']}/"


def attach_paths(inputs, paths):
    if not inputs or not paths:
        return inputs, None
    downs = [event for event in inputs if event["kind"] == "touch down"]
    if len(downs) != len(paths):
        return inputs, f"the window's touch schedule has {len(paths)} touches and MIUIInput logged {len(downs)} touch downs, so no touch got its path"
    placed = {id(event): path for event, path in zip(downs, paths)}
    return [{**event, "path": placed[id(event)]} if id(event) in placed else event for event in inputs], f"each of the {len(paths)} touches has its path from the window's touch schedule"


def log_local_epoch(text):
    return calendar.timegm(time.strptime(text[:19], "%Y-%m-%d %H:%M:%S")) + float("0" + text[19:])


def ios_keystrokes(log_path):
    if not log_path.exists():
        return [], None
    offsets = []
    typed = []
    for line in log_path.read_text(errors="replace").splitlines():
        found = re.match(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+) .*?PAGELAB (.*)$", line)
        if not found:
            continue
        local, body = log_local_epoch(found.group(1)), found.group(2)
        mark = re.match(r"time .* (\d{13})$", body)
        if mark:
            offsets.append(int(mark.group(1)) / 1000 - local)
        key = re.match(r"search local (\d+)", body)
        if key:
            typed.append((local, int(key.group(1))))
    if not typed:
        return [], None
    if not offsets:
        return [], f"{len(typed)} keystroke receipts logged, but no PAGELAB time line puts the log's local clock on epoch, so they are left out"
    offset = statistics.median(offsets)
    spread_ms = round((max(offsets) - min(offsets)) * 1000)
    events = [{"kind": "keystroke received by the app", "epoch": local + offset - delay / 1000} for local, delay in typed]
    return events, (f"{len(events)} keystrokes, each at the app's receipt of it (PAGELAB search local, less its own delay); the log's local clock is put on epoch by "
                    f"{len(offsets)} PAGELAB time lines that carry both, which agree to {spread_ms} ms")


def interaction_digest(inputs):
    if not inputs:
        return None
    responses = [entry["response_ms"] for entry in inputs if entry["response_ms"] is not None]
    settles = [entry["settle_ms"] for entry in inputs if entry["settle_ms"] is not None]
    motions = [entry["motion_ms"] for entry in inputs if entry.get("motion_ms") is not None]
    frames = [entry.get("frames") or entry.get("recording_cadence") for entry in inputs]
    frames = [f for f in frames if f]
    return {
        "inputs": len(inputs),
        "response_ms_p50": percentile(responses, 0.5), "response_ms_max": max(responses, default=None),
        "settle_ms_p50": percentile(settles, 0.5), "settle_ms_max": max(settles, default=None),
        "motion_ms_p50": percentile(motions, 0.5), "motion_ms_max": max(motions, default=None),
        "not_settled": sum(1 for entry in inputs if not entry["settled_before_next_input"]),
        "frames_over_16_7_ms": sum(f["over_16_7_ms"] for f in frames) if frames else None,
        "frames_over_33_ms": sum(f["over_33_ms"] for f in frames) if frames else None,
        "worst_frame_ms": max((f["max_ms"] for f in frames), default=None),
    }


def build_bundle(platform, label):
    out = OUT_ROOT / platform / label
    raw_path = out / "raw.json"
    raw = json.loads(raw_path.read_text()) if raw_path.exists() else {"scenarios": {}}
    summary_path = out / "summary.json"
    analysed = json.loads(summary_path.read_text()).get("scenarios", {}) if summary_path.exists() else {}
    for name, parts in raw["scenarios"].items():
        for part in parts:
            if not part.get("recording"):
                continue
            earlier = next((e for e in analysed.get(name, []) if e.get("part") == part.get("part") and part.get("capture_id") and e.get("capture_id") == part.get("capture_id")), None)
            frames_dir = out / "frames" / name / part["part"]
            cached = (earlier or {}).get("recording_analysis") or {}
            stills = len(list(frames_dir.glob("*.jpg"))) if frames_dir.is_dir() else -1
            telemetry = (out / part["recording"]).with_name(f"{Path(part['recording']).stem}.gesture-telemetry.json")
            if (cached.get("analysis_version") == ANALYSIS_VERSION and cached.get("capture_id") == part.get("capture_id") and cached.get("frames_extracted") == stills
                    and cached.get("gesture_telemetry_sha1") == file_sha1(telemetry) and not str(cached.get("gesture_telemetry_sha1")).startswith("unreadable")
                    and "error" not in cached):
                part["recording_analysis"] = cached
                part["clock"] = earlier.get("clock")
                part["frames"] = earlier.get("frames")
            else:
                log(f"analysing {name}/{part['part']}")
                try:
                    analyse_part(platform, out, name, part)
                except Exception as problem:
                    part["recording_analysis"] = {"error": f"analysis failed, retried on the next bundle run: {type(problem).__name__}: {problem}"[:600]}
                    log(f"analysis of {name}/{part['part']} failed: {problem}")
            part["per_input_summary"] = interaction_digest((part.get("recording_analysis") or {}).get("inputs"))
            interactions = part.get("pagelab", {}).get("interactions", [])
            if interactions:
                part["app_frame_probe"] = summarize_interactions(interactions)
    raw["scenario_descriptions"] = dict(SCENARIOS)
    (out / "summary.json").write_text(json.dumps(raw, indent=2))
    (out / "summary.md").write_text(markdown(platform, label, raw))
    log(f"bundle ready: {out}")
    return out


def cell(value):
    return "–" if value is None else str(value)


def markdown(platform, label, raw):
    lines = [f"# Phone perf bundle: {platform}, {label}", ""]
    for key in ("commit", "build", "device", "captured_at", "harness_commit"):
        if raw.get(key):
            lines.append(f"- **{key}:** {raw[key] if not isinstance(raw[key], dict) else json.dumps(raw[key])}")
    host = raw.get("host") or {}
    if host.get("host"):
        details = ", ".join(filter(None, [host.get("model"), f"{host['cores']} cores" if host.get("cores") else None]))
        lines.append(f"- **capture host:** {host['host']} ({details}){'; ' + raw['host_rule'] if raw.get('host_rule') else ''}")
    loaded = [f"{name}/{part.get('part')}" for name, parts in raw["scenarios"].items() for part in parts if (part.get("host") or {}).get("under_load")]
    if loaded:
        lines.append(f"- **timings taken with the host under load:** {', '.join(loaded)} (each one's note says why)")
    physical = platform == "ios" and isinstance(raw.get("device"), dict) and raw["device"].get("physical_iphone")
    if physical:
        lines += ["", "**A physical iPhone.** Frame health per window is the device's own (`device_frame_health`, from agent-device's perf frames). The device has no status bar override, so each recording is placed on the Mac's clock by agent-device's recording start and counts as aligned only when every tap and gesture agent-device stamped is followed by a changed frame within 1 s (the Alignment table). CPU and the app's PAGELAB log aren't read on the device, so the probe tables and state checks are empty there."]
    elif platform == "ios":
        lines += ["", "**Simulator timings are not device timings.** Frame pacing, GPU cost (Liquid Glass, blur), touch latency, thermals and launch from real storage don't carry over to an iPhone; animation lengths, the order things appear in and the app's own JavaScript and UI-thread work do. A simulator recording gets a frame only when the screen changes, so its cadence says whether motion kept moving, not how many refreshes were missed.",
                  "", "Timeline: every recording is placed on the Mac's clock by status bar flashes at known Mac times, two just before the first input (the clock set to 9:42, then 9:43) and two just after the last (9:44, then 9:45). The simulator's recorder keeps frames in the order they were shown but sometimes restarts their timestamps part way through; each run of rising timestamps is placed by the flashes it holds, two flashes in one run must agree within 250 ms, and a part whose runs can't all be placed, or in which a tap agent-device stamped has no changed frame within 1 s after the stamp, is left untimed. The Alignment table gives each recording's verdict and how it was proven. The simulator draws a status bar change up to about 0.2 s late, so input times carry about that much uncertainty. A tap's response is unmeasured on the simulator, since the touch lands somewhere between the press request and its return, so each tap's motion is timed from the first frame it changed; gestures are placed by agent-device's gesture telemetry, or bounded like taps when its start isn't known (each part's `gesture_placement` says how), launches and resumes by the harness's calls, and keystrokes by the app's own receipt of each one (`PAGELAB search local`), on the same clock."]
    else:
        lines += ["", "Frames: `dumpsys gfxinfo` counts every frame the app drew in the window. The per-input frame times come from `framestats` read every 0.3 s through the window; that is best effort, since framestats keeps about 120 frames, and each part's `frame_timeline_coverage` gives the polls, the failed polls and the possible gaps. The phone refreshes at 120 Hz: a frame over 8.3 ms misses a refresh.",
                  "", "Timeline: one clock, the phone's. Each recording frame has screenrecord's own stamp, each touch is the phone's MIUIInput line, each launch its START line, each keystroke the app's own receipt time (`PAGELAB search local`), and framestats is moved to the same clock through one log line read in both clocks."]
    lines += ["", "Response is input to the first changed frame. Settle is input to the last change before 0.5 s with no change (or before the next input)." + (f" A change is at least {IOS_MOVED_POINTS} points moving more than {IOS_STILL_LEVELS} of 255 grey levels, so the deck's slowly drifting backdrop reads as still." if platform == "ios" else "") + " Motion is the first changed frame to that same last change, the one figure every input has on both platforms. `not settled` counts inputs whose motion was still going when the next input came, and bounded inputs whose motion is marked ambiguous.",
              "", "## Per scenario", "", "| scenario | part | inputs | response p50 / max ms | settle p50 / max ms | motion p50 / max ms | not settled | frames >16.7 / >33 ms in interactions | worst frame ms | janky % | start ms | app CPU % | window s | note |", "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for name in SCENARIO_NAMES:
        for part in raw["scenarios"].get(name, []):
            digest = part.get("per_input_summary") or {}
            gfx = part.get("gfxinfo") or {}
            analysis = part.get("recording_analysis") or {}
            start = (part.get("am_start") or {}).get("TotalTime") or part.get("open_command_ms")
            analysis_error = analysis.get("error") or analysis.get("input_timing")
            invalid = f"INVALID: {part['invalid']}" if part.get("invalid") else None
            if (part.get("host") or {}).get("under_load"):
                invalid = "; ".join(filter(None, [invalid, f"host under load: {part['host']['why']}"]))
            note = "; ".join(filter(None, [invalid, analysis.get("gestures_unplaced"), part.get("skipped") or part.get("error") or analysis_error or part.get("note")]))
            lines.append("| " + " | ".join([name, part.get("part", ""), cell(digest.get("inputs")),
                                           f"{cell(digest.get('response_ms_p50'))} / {cell(digest.get('response_ms_max'))}",
                                           f"{cell(digest.get('settle_ms_p50'))} / {cell(digest.get('settle_ms_max'))}",
                                           f"{cell(digest.get('motion_ms_p50'))} / {cell(digest.get('motion_ms_max'))}", cell(digest.get("not_settled")),
                                           f"{cell(digest.get('frames_over_16_7_ms'))} / {cell(digest.get('frames_over_33_ms'))}", cell(digest.get("worst_frame_ms")),
                                           cell(gfx.get("janky_percent")), cell(start), cell(part.get("app_cpu_percent_of_one_core")),
                                           cell(analysis.get("window_end_s") or analysis.get("container_duration_s")), str(note).replace("|", "/")[:400]]) + " |")
    if platform == "android":
        lines += ["", "## Whole windows (`dumpsys gfxinfo`)", "", "| scenario | part | frames | janky % | p50 | p90 | p95 | p99 | >8.3ms | >16.7ms | >33ms |", "|---|---|---|---|---|---|---|---|---|---|---|"]
        for name in SCENARIO_NAMES:
            for part in raw["scenarios"].get(name, []):
                gfx = part.get("gfxinfo") or {}
                if gfx:
                    lines.append(f"| {name} | {part.get('part')} | {cell(gfx.get('total_frames'))} | {cell(gfx.get('janky_percent'))} | {cell(gfx.get('p50_ms'))} | {cell(gfx.get('p90_ms'))} | {cell(gfx.get('p95_ms'))} | {cell(gfx.get('p99_ms'))} | {cell(gfx.get('over_8_3_ms'))} | {cell(gfx.get('over_16_7_ms'))} | {cell(gfx.get('over_33_ms'))} |")
    if platform == "ios":
        lines += ["", "## Alignment (each recording on the Mac's clock)", "", "| scenario | part | verdict | how it was proven, or why it was refused |", "|---|---|---|---|"]
        for name in SCENARIO_NAMES:
            for part in raw["scenarios"].get(name, []):
                aligned = (part.get("recording_analysis") or {}).get("alignment")
                if aligned:
                    detail = aligned.get("proof") if aligned.get("verdict") == "proven" else aligned.get("reason")
                    if aligned.get("verdict") == "proven" and aligned.get("tap_stamps"):
                        detail = f"{detail}; {aligned['tap_stamps']}"
                    lines.append(f"| {name} | {part.get('part')} | {aligned.get('verdict')} | {str(detail).replace('|', '/')} |")
    usable_rows = []
    for name in SCENARIO_NAMES:
        for part in raw["scenarios"].get(name, []):
            for index, entry in enumerate((part.get("recording_analysis") or {}).get("inputs") or [], 1):
                if "usable_ms" in entry or "usable_note" in entry:
                    usable_rows.append(f"| {name} | {part.get('part')} | {index} | {entry['kind']} | {entry['rec_s']} | {cell(entry.get('usable_ms'))} | {cell(entry.get('usable_ms_from_return'))} | {cell(entry.get('usable_at_s'))} | {cell(entry.get('settled_frame_s'))} | {entry.get('usable_note') or ''} |")
    if usable_rows:
        lines += ["", "## Time to a usable page", "", "The page is usable at the first frame from which the page's own area (between the status bar and the bottom bar) matches the page it settles on, so a white, blank or placeholder screen doesn't count however still it is; each part's `usable_page_rule` gives the thresholds. Times are from the input (from the request for a bounded input; `from return` is from the call's return).", "",
                  "| scenario | part | # | kind | at s | usable ms | from return ms | usable at s | settled frame at s | note |", "|---|---|---|---|---|---|---|---|---|---|"] + usable_rows
    lines += ["", "## Every input", "", "`held` is the finger's time on the screen (Android, from MIUIInput's down and up lines; iPhone gestures with exact telemetry, from agent-device's gesture length) and `after release` the time from the release to the last change, so a drag's own length is kept apart from the motion it leaves running.", "",
              "| scenario | part | # | kind | at s | response ms | settle ms | motion ms | held ms | after release ms | frames | p90 ms | worst ms | >16.7 / >33 |", "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for name in SCENARIO_NAMES:
        for part in raw["scenarios"].get(name, []):
            for index, entry in enumerate((part.get("recording_analysis") or {}).get("inputs") or [], 1):
                f = entry.get("frames") or entry.get("recording_cadence") or {}
                response = cell(entry["response_ms"]) if entry["response_ms"] is not None or "response_note" not in entry else "unmeasured"
                settle = cell(entry["settle_ms"])
                motion = cell(entry.get("motion_ms")) if "motion_note" not in entry else "ambiguous"
                lines.append(f"| {name} | {part.get('part')} | {index} | {entry['kind']} | {entry['rec_s']} | {response} | {settle} | {motion} | {cell(entry.get('held_ms'))} | {cell(entry.get('after_release_ms'))} | {cell(f.get('frames'))} | {cell(f.get('p90_ms'))} | {cell(f.get('max_ms'))} | {cell(f.get('over_16_7_ms'))} / {cell(f.get('over_33_ms'))} |")
    lines += ["", "## The app's own frame probe (`PAGELAB perf`, lab builds)", "", "| scenario | part | interaction | count | ui samples | ui p50 | ui p90 median / worst | ui worst | ui slow frames | js p90 | renders |", "|---|---|---|---|---|---|---|---|---|---|---|"]
    for name in SCENARIO_NAMES:
        for part in raw["scenarios"].get(name, []):
            for interaction, values in (part.get("app_frame_probe") or {}).items():
                lines.append(f"| {name} | {part.get('part')} | {interaction} | {values['count']} | {values['ui_samples']} | {cell(values['ui_p50_ms_median'])} | {cell(values['ui_p90_ms_median'])} / {cell(values['ui_p90_ms_worst'])} | {cell(values['ui_max_ms_worst'])} | {cell(values['ui_slow_frames_total'])} | {values['js_p90_ms_median']} | {values['renders_median']} |")
    memory = raw.get("memory")
    if isinstance(memory, dict) and "total_mb" in memory:
        each = ", ".join(f"{m['name']} {m['footprint_mb']} (RSS {m['rss_mb']})" if "footprint_mb" in m else f"{m['name']} {m.get('pss_mb', m.get('rss_mb'))}" for m in memory["processes"])
        rss = f" RSS for the same processes: {memory['rss_total_mb']} MB." if memory.get("rss_total_mb") is not None else ""
        lines += ["", "## Memory", "", f"At the end of the run: **{memory['total_mb']} {memory['unit']}** ({memory['measure']}; {memory['scope']}): {each}.{rss}"]
        if memory.get("error"):
            lines.append(f"Unmeasured: {memory['error']}")
        if memory.get("excluded"):
            lines.append("Not counted: " + ", ".join(f"{m['name']} {m['rss_mb']} ({m['why']})" for m in memory["excluded"]))
    elif memory:
        lines += ["", f"Memory at the end of the run: {json.dumps(memory)}"]
    series = raw.get("memory_series") or []
    if series:
        with_rss = any("rss_total_mb" in point for point in series)
        lines += ["", "Through the run (the same measure, after each scenario; a new app pid means the scenario relaunched the app):", "",
                  "| when | total MB | app process MB | app pid |" + (" RSS total MB (secondary) |" if with_rss else ""), "|---|---|---|---|" + ("---|" if with_rss else "")]
        for point in series:
            rss_cell = f" {cell(point.get('rss_total_mb'))} |" if with_rss else ""
            lines.append(f"| {point['at']} | {cell(point.get('total_mb'))} | {cell(point.get('app_mb'))} | {cell(point.get('app_pid'))} |{rss_cell}" if not point.get("error") else f"| {point['at']} | unmeasured: {str(point['error']).replace('|', '/')} | | |" + (" |" if with_rss else ""))
    lines += ["", f"Recordings are `<scenario>/<part>.mp4`; frames are `frames/<scenario>/<part>/NNNNN.jpg` at {FRAME_RATE[platform]} fps on each recording's timeline (frame n at (n - 1) / {FRAME_RATE[platform]} s), the same timeline as every input's `at s`. Raw dumps sit beside each recording.", ""]
    return "\n".join(lines)


def scenario_list(only):
    if not only:
        return SCENARIO_NAMES
    wanted = [name.strip() for name in only.split(",") if name.strip()]
    unknown = [name for name in wanted if name not in SCENARIO_NAMES]
    if unknown:
        raise SystemExit(f"unknown scenarios: {', '.join(unknown)}; known: {', '.join(SCENARIO_NAMES)}")
    return wanted


def check_build(part, log_text, commit):
    stamps = sorted(set(re.findall(r"(?:PAGELAB|ARDIA) build ([0-9a-f]{7,40})\b", log_text)))
    if not commit:
        part["build_check"] = "not checked: the bundle names no commit"
        return
    if not stamps:
        part["build_check"] = "not checked in this window: the app didn't launch inside it, so it logged no build line; launch windows (cold start) and the warm-up carry the check"
        return
    wrong = [stamp for stamp in stamps if not (stamp.startswith(commit) or commit.startswith(stamp))]
    if wrong:
        part["invalid"] = (f"the app that ran in this window logged build {wrong[0][:9]}, not the bundle's commit {commit[:9]}, "
                           "so the install isn't the build this bundle names")
        log(f"INVALID {part.get('part')}: {part['invalid']}")
    else:
        part["build_check"] = f"the app logged build {stamps[0][:9]}, the bundle's commit"


def check_touches(part, log_text):
    devices = re.findall(rf"MIUIInput.*publisher action=0x0, deviceId=(\d+),.*{re.escape(ANDROID_PACKAGE)}/", log_text)
    distinct = sorted(set(devices))
    problems = []
    if len(distinct) > 1:
        problems.append(f"touches came from {len(distinct)} input devices ({', '.join(distinct)}), so another process drove the phone during this window")
    scheduled = part.get("touch_paths")
    if scheduled is not None and len(devices) != len(scheduled):
        problems.append(f"MIUIInput logged {len(devices)} touch downs for the {len(scheduled)} the window's schedule sent")
    if problems:
        part["invalid"] = "; ".join(filter(None, [part.get("invalid"), *problems]))
        log(f"INVALID {part.get('part')}: {'; '.join(problems)}")
    elif scheduled is not None:
        part["touch_check"] = f"{len(devices)} touch downs from one input device, matching the window's {len(scheduled)} scheduled touches"


def check_state(platform_name, name, part, log_text):
    expected = EXPECTED_STATE[platform_name].get(name)
    if not expected or part.get("skipped") or part.get("part") == "typing":
        return
    if part.get("physical_device"):
        part["state_check"] = {"skipped": "a physical iPhone's PAGELAB log isn't read (agent-device's log stream relaunches the app), so its windows are checked only in the stills"}
        return
    checks = []
    short = []
    for pattern, count, what in expected:
        seen = len(re.findall(pattern, log_text))
        checks.append({"marker": pattern, "expected": count, "seen": seen, "means": what})
        if seen < count:
            short.append(f"{what} (`{pattern}`) was logged {seen} of the {count} times")
    part["state_check"] = checks
    if short:
        part["invalid"] = f"the inputs didn't drive the app: {'; '.join(short)} this scenario's inputs should cause, so this window doesn't show the interaction it names"
        log(f"INVALID {name}/{part.get('part')}: {part['invalid']}")


def legacy_identity(platform_name, device):
    if not isinstance(device, dict):
        return None
    if device.get("physical_iphone"):
        return f"physical iPhone {device['physical_iphone']} on {device.get('host')}"
    if platform_name == "android" and device.get("serial"):
        return f"Android phone {device['serial']}"
    if platform_name == "ios" and device.get("udid") and device.get("host"):
        return f"iOS simulator {device['udid']} in {SIM_SET or 'the default device set'} on {device['host']}"
    return None


FOOTPRINT_UNITS = {"B": 1 / 1048576, "KB": 1 / 1024, "MB": 1.0, "GB": 1024.0}
HOST_SWAP_GROWTH_MB = 128
CALM_SWAP_GROWTH_MB = 64
CALM_MEMORY_FREE_PERCENT = 20
CALM_SAMPLE_GAP_S = 10


def parse_footprints(text):
    found = {}
    for match in re.finditer(r"\[(\d+)\]: \S+\s+Footprint: ([0-9.]+) (B|KB|MB|GB)\b", text):
        found[int(match.group(1))] = round(float(match.group(2)) * FOOTPRINT_UNITS[match.group(3)], 1)
    return found


def parse_host_mac(text):
    lines = text.strip().splitlines()
    load = re.search(r"\{\s*([0-9.]+)\s+([0-9.]+)\s+([0-9.]+)", text)
    swap = re.search(r"used = ([0-9.]+)M", text)
    free = re.search(r"memory free percentage: (\d+)%", text)
    return {"host": lines[4].strip() if len(lines) > 4 else None, "model": lines[5].strip() if len(lines) > 5 else None,
            "cores": int(lines[1]) if len(lines) > 1 and lines[1].strip().isdigit() else None,
            "load1": float(load.group(1)) if load else None, "load5": float(load.group(2)) if load else None,
            "swap_used_mb": float(swap.group(1)) if swap else None, "memory_free_percent": int(free.group(1)) if free else None}


def parse_host_linux(text):
    lines = text.strip().splitlines()
    fields = dict(re.findall(r"^(\w+):\s+(\d+) kB", text, re.M))
    load = lines[0].split() if lines else []
    total, available = int(fields.get("MemTotal", 0)), int(fields.get("MemAvailable", 0))
    return {"host": lines[-1].strip() if lines else None, "model": None,
            "cores": int(lines[1]) if len(lines) > 1 and lines[1].strip().isdigit() else None,
            "load1": float(load[0]) if load else None, "load5": float(load[1]) if len(load) > 1 else None,
            "swap_used_mb": round((int(fields.get("SwapTotal", 0)) - int(fields.get("SwapFree", 0))) / 1024, 1) if "SwapTotal" in fields else None,
            "memory_free_percent": round(100 * available / total) if total else None}


def linux_host_sample():
    text = run(["bash", "-c", "cat /proc/loadavg; nproc; grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo; hostname"], timeout=30).stdout
    return {**parse_host_linux(text), "at": round(time.time(), 1)}


def host_verdict(before, after, load_factor):
    why = []
    cores = (before or {}).get("cores") or (after or {}).get("cores")
    peak = max((sample.get("load1") or 0) for sample in (before or {}, after or {}))
    if cores and peak > cores * load_factor:
        why.append(f"load {peak:g} on {cores} cores")
    if before and after and before.get("swap_used_mb") is not None and after.get("swap_used_mb") is not None:
        grown = after["swap_used_mb"] - before["swap_used_mb"]
        if grown > HOST_SWAP_GROWTH_MB:
            why.append(f"swap grew {grown:.0f} MB during it")
    return {"under_load": bool(why), "why": "; ".join(why) or None, "before": before, "after": after}


def sample_problems(sample, load_factor):
    missing = [name for name, key in (("cores", "cores"), ("load", "load1"), ("memory free", "memory_free_percent"), ("swap", "swap_used_mb")) if sample.get(key) is None]
    if missing:
        return [f"no reading for {', '.join(missing)} from {sample.get('host') or 'the capture host'}"]
    problems = []
    if sample["load1"] > sample["cores"] * load_factor:
        problems.append(f"load {sample['load1']:g} on {sample['cores']} cores")
    if sample["memory_free_percent"] < CALM_MEMORY_FREE_PERCENT:
        problems.append(f"{sample['memory_free_percent']}% memory free")
    return problems


def wait_for_calm(sample, load_factor, timeout_s, clock=time.monotonic, sleep=time.sleep):
    deadline = clock() + timeout_s
    qualifying = None
    problems = []
    while True:
        current = sample()
        if clock() > deadline:
            problems = problems or ["the wait ran out while the host was being read"]
            break
        own = sample_problems(current, load_factor)
        if own:
            qualifying, problems = None, own
        elif qualifying is None:
            qualifying, problems = current, ["one calm sample can't show whether swap is growing"]
        elif current["swap_used_mb"] - qualifying["swap_used_mb"] > CALM_SWAP_GROWTH_MB:
            problems = [f"swap grew {current['swap_used_mb'] - qualifying['swap_used_mb']:.0f} MB in {CALM_SAMPLE_GAP_S} s"]
            qualifying = current
        else:
            return current
        if clock() + CALM_SAMPLE_GAP_S > deadline:
            break
        sleep(CALM_SAMPLE_GAP_S)
    raise SystemExit(f"{current.get('host') or 'the capture host'} isn't calm within {timeout_s:g} s ({'; '.join(problems)}), so its timings wouldn't be comparable; "
                     f"calm takes two calm samples {CALM_SAMPLE_GAP_S} s apart, so --calm-wait needs at least {CALM_SAMPLE_GAP_S}. Wait for the host to settle, "
                     "move to a quieter host, or run without --require-calm and let summary.md mark the scenarios")


def memory_point(moment, measure):
    try:
        taken = measure()
    except Exception as problem:
        return {"at": moment, "error": f"{type(problem).__name__}: {problem}"[:300]}
    point = {"at": moment, "taken": time.strftime("%H:%M:%S"), "total_mb": taken.get("total_mb"), "app_mb": taken.get("app_mb"), "app_pid": taken.get("app_pid")}
    if taken.get("rss_total_mb") is not None:
        point["rss_total_mb"] = taken["rss_total_mb"]
    if taken.get("error"):
        point["error"] = taken["error"]
    return point


def save_raw(out, raw):
    (out / "raw.json").write_text(json.dumps(raw, indent=2))


def capture(platform_name, driver, args, install_target):
    server = FixtureServer() if platform_name == "android" else None
    out = driver.out
    raw_path = out / "raw.json"
    raw = json.loads(raw_path.read_text()) if raw_path.exists() and args.only else {"scenarios": {}}
    commit = args.commit or raw.get("commit") or git_commit()
    build = str(install_target) if install_target else raw.get("build")
    if raw["scenarios"] and (raw.get("commit") != commit or (install_target and raw.get("build") != build)):
        raise SystemExit(f"{out} holds a capture of {raw.get('commit')} ({raw.get('build')}); a partial run of {commit} ({build}) would mix builds under one label. Use a new label.")
    saved = raw.get("device_identity") or legacy_identity(platform_name, raw.get("device"))
    if raw["scenarios"] and saved != driver.identity():
        raise SystemExit(f"{out} holds a capture from {saved or 'a device the bundle does not name'}; a partial run on {driver.identity()} would mix devices under one label. Use a new label.")
    raw["device_identity"] = driver.identity()
    try:
        raw["device"] = driver.prepare_device()
        if install_target:
            driver.install(install_target)
        raw["commit"] = commit
        raw["build"] = build
        raw["captured_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
        raw["harness_commit"] = git_commit()
        measure = driver.memory_tree if platform_name == "android" else driver.memory
        load_factor = getattr(args, "calm_load", 1.0) or 1.0
        raw["host"] = driver.host_sample()
        raw["host_rule"] = (f"a scenario's timings are marked under load when the capture host's 1-minute load is over {load_factor:g} x its cores before or after it, "
                            f"or its swap grows more than {HOST_SWAP_GROWTH_MB} MB during it")
        series = raw.setdefault("memory_series", [])
        driver.warm_up()
        if not args.only or not series:
            series[:] = [memory_point("start: after the warm-up, the app resting on the long page", measure)]
        for name in scenario_list(args.only):
            log(f"{platform_name}: {name}")
            if getattr(args, "require_calm", False):
                before = wait_for_calm(driver.host_sample, load_factor, getattr(args, "calm_wait", 180))
            else:
                before = driver.host_sample()
            try:
                raw["scenarios"][name] = [{**part, "commit": commit, "build": build} for part in driver.scenario(name)]
                for part in raw["scenarios"][name]:
                    window_text = driver.window_log(name, part)
                    check_state(platform_name, name, part, window_text)
                    check_build(part, window_text, commit)
                    if platform_name == "android":
                        check_touches(part, window_text)
            except Exception as problem:
                raw["scenarios"][name] = [{"part": "main", "error": f"{type(problem).__name__}: {problem}"[:800]}]
                log(f"{name} failed: {problem}")
            verdict = host_verdict(before, driver.host_sample(), load_factor)
            for part in raw["scenarios"].get(name, []):
                part["host"] = verdict
            series.append(memory_point(f"after {name}", measure))
            save_raw(out, raw)
        try:
            raw["memory"] = measure()
        except Exception as problem:
            raw["memory"] = {"unit": "MB", "error": f"the final memory read failed: {type(problem).__name__}: {problem}"[:300]}
        save_raw(out, raw)
    finally:
        if server:
            server.close()
    build_bundle(platform_name, args.label)
    invalid = [f"{name}/{part.get('part')}" for name, parts in raw["scenarios"].items() for part in parts if part.get("invalid")]
    if invalid:
        raise SystemExit(f"{len(invalid)} window(s) didn't drive the app and are marked invalid in the bundle: {', '.join(invalid)}")


def android_apk(args):
    if args.apk:
        return Path(args.apk)
    if not args.commit:
        return None
    short = args.commit[:9]
    built = sorted(APK_DIR.glob(f"*-{short}.apk"), key=lambda path: path.stat().st_mtime)
    if built:
        return built[-1]
    name = f"perf-hillclimb-{short}"
    log(f"building {name} in corex's bots container")
    script = ("b=$HOME/Developer/ardia-android-build; mkdir -p $b; [ -d $b/src/.git ] || git clone -q --no-checkout "
              "https://github.com/ardia-browser/ardia.git $b/src; git -C $b/src fetch -q origin main; "
              f"git -C $b/src show FETCH_HEAD:apps/phone/scripts/corex-build > $b/corex-build.run; bash $b/corex-build.run {name} {args.commit}")
    subprocess.run(["docker", "exec", "-i", "bots", "bash", "-lc", script], check=True, timeout=3600)
    return APK_DIR / f"{name}.apk"


def android_window(args):
    if not 0 < args.seconds <= 150:
        raise SystemExit("a window runs at most 150 s, so screenrecord's 170 s limit covers all of it")
    driver = Android(args.label, args.serial)
    server = FixtureServer()
    try:
        driver.prepare_device()
        if args.fresh:
            driver.ready_on_page()
        def open_window(folder):
            log(f"window open for {args.seconds} s: recording now, do the agentos steps for {args.scenario}")
            hold(args.seconds)
        part = driver.window(args.scenario, args.part, open_window, settle=0.5, scheduled=False)
        part["driven_by"] = "agentos MCP runbook (README)"
        check_touches(part, driver.window_log(args.scenario, part))
    finally:
        server.close()
    raw_path = driver.out / "raw.json"
    raw = json.loads(raw_path.read_text()) if raw_path.exists() else {"scenarios": {}}
    parts = [p for p in raw["scenarios"].get(args.scenario, []) if p.get("part") != args.part and not p.get("skipped")]
    raw["scenarios"][args.scenario] = parts + [part]
    save_raw(driver.out, raw)
    build_bundle("android", args.label)


def main():
    parser = argparse.ArgumentParser(prog="hillclimb", description="Phone perf hillclimb harness; see README.md")
    sub = parser.add_subparsers(dest="command", required=True)
    android = sub.add_parser("android")
    android.add_argument("label")
    android.add_argument("--commit")
    android.add_argument("--apk")
    android.add_argument("--serial", default=ANDROID_SERIAL)
    android.add_argument("--only")
    window = sub.add_parser("android-window")
    window.add_argument("label")
    window.add_argument("scenario", choices=SCENARIO_NAMES)
    window.add_argument("part")
    window.add_argument("seconds", type=float, help="at most 150, so screenrecord's 170 s limit covers the whole window")
    window.add_argument("--serial", default=ANDROID_SERIAL)
    window.add_argument("--fresh", action="store_true")
    ios = sub.add_parser("ios")
    ios.add_argument("label")
    ios.add_argument("--commit")
    ios.add_argument("--app")
    ios.add_argument("--only")
    ios.add_argument("--device", help="a physical iPhone's UDID (agent-device bound to it in AGENT_DEVICE); the simulator stays the default")
    for command in (android, ios):
        command.add_argument("--require-calm", action="store_true", help="wait up to --calm-wait seconds before each scenario for the capture host to be calm, then refuse to go on")
        command.add_argument("--calm-wait", type=float, default=180)
        command.add_argument("--calm-load", type=float, default=1.0, help="how many times the host's core count its 1-minute load may reach")
    bundle = sub.add_parser("bundle")
    bundle.add_argument("platform", choices=["android", "ios"])
    bundle.add_argument("label")
    sub.add_parser("scenarios")
    args = parser.parse_args()
    if args.command == "scenarios":
        for name, text in SCENARIOS:
            print(f"{name}\t{text}")
    elif args.command == "android":
        capture("android", Android(args.label, args.serial), args, android_apk(args))
    elif args.command == "android-window":
        android_window(args)
    elif args.command == "ios":
        capture("ios", IPhoneDevice(args.label, args.device) if args.device else IPhone(args.label), args, args.app)
    elif args.command == "bundle":
        build_bundle(args.platform, args.label)


if __name__ == "__main__":
    main()
