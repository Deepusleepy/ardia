import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { forgetRunningDownloads, noteDownloadEnded, noteDownloadsReported, noteDownloadStarted, useRunningDownloads } from "./running.ts";
import { forgetDownloadOutcomes, forgetFailedDownload, forgetFailuresOfLink, forgetPrivateFailures, markFailuresSeen, noteDownloadFailed, noteDownloadSucceeded, onFailuresForgotten, useDownloadOutcomes } from "./outcomes.ts";
import { anyPrivate, cancelDownloadLabel, combinedProgress, DOWNLOAD_CHECK_MS, DOWNLOAD_INDICATOR_DELAY_MS, downloadHeaders, downloadSlot, failedDownloadsLabel, indicatorLabel, indicatorSlop, KEPT_FAILED_DOWNLOADS, rowFraction, runningDetail, slotAnnouncement, slotLabel } from "./runningRules.ts";

const row = (bytes: number, total: number | null, fraction: number | null = null) => ({ bytes, total, fraction });

test("the ring shows one download's share, several downloads' combined bytes, and spins when any size is unknown", () => {
  assert.equal(combinedProgress([row(45, 100, 0.45)]), 0.45);
  assert.equal(combinedProgress([row(50, 100), row(150, 300)]), 0.5);
  assert.equal(combinedProgress([row(50, 100), row(10, null)]), null);
  assert.equal(combinedProgress([]), null);
  assert.equal(rowFraction(row(30, 60)), 0.5);
  assert.equal(rowFraction(row(30, null)), null);
});

test("the ring is spoken as Downloads, how many are running and the share in steps of ten, so it updates politely", () => {
  assert.equal(indicatorLabel(1, 0.456), "Downloads, 1 in progress, 40%");
  assert.equal(indicatorLabel(2, 0.5), "Downloads, 2 in progress, 50%");
  assert.equal(indicatorLabel(2, null), "Downloads, 2 in progress");
});

test("a running download's row says how far it is, what it waits for, or what it has so far", () => {
  assert.equal(runningDetail({ ...row(1_200_000, 2_700_000, 0.444), isQueued: false }), "44% · 1.2 MB of 2.7 MB");
  assert.equal(runningDetail({ ...row(0, null), isQueued: true }), "Waiting");
  assert.equal(runningDetail({ ...row(0, null), isQueued: false }), "Downloading…");
  assert.equal(runningDetail({ ...row(512_000, null), isQueued: false }), "512 KB so far");
  assert.equal(cancelDownloadLabel("otter.pdf"), "Cancel otter.pdf");
});

test("the ring waits 800 ms after a download starts, so a fast one shows nothing, and goes once nothing runs", () => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 0 });
  try {
    forgetRunningDownloads();
    noteDownloadStarted("1", "a.pdf", false, 100, 0);
    assert.equal(useRunningDownloads.getState().indicatorShown, false);
    mock.timers.tick(DOWNLOAD_INDICATOR_DELAY_MS - 1);
    assert.equal(useRunningDownloads.getState().indicatorShown, false);
    noteDownloadEnded("1");
    mock.timers.tick(10);
    assert.equal(useRunningDownloads.getState().indicatorShown, false);
    noteDownloadStarted("2", "b.pdf", false, 100, Date.now());
    mock.timers.tick(DOWNLOAD_INDICATOR_DELAY_MS);
    assert.equal(useRunningDownloads.getState().indicatorShown, true);
    noteDownloadsReported([{ id: "2", fileName: "b.pdf", bytes: 40, total: 100, fraction: 0.4, isQueued: false }], Date.now());
    assert.deepEqual(useRunningDownloads.getState().running.map((item) => [item.id, item.bytes, item.isPrivate]), [["2", 40, false]]);
    noteDownloadsReported([], Date.now());
    assert.deepEqual(useRunningDownloads.getState(), { running: [], indicatorShown: false });
  } finally {
    forgetRunningDownloads();
    mock.timers.reset();
  }
});

test("a download the system reports before the page names it keeps its first sighting and learns whether it is private", () => {
  forgetRunningDownloads();
  noteDownloadsReported([{ id: "7", fileName: "c.zip", bytes: 0, total: null, fraction: null, isQueued: true }], 1000);
  noteDownloadStarted("7", "c.zip", true, 500, 1500);
  const [only] = useRunningDownloads.getState().running;
  assert.equal(only!.firstSeen, 1000);
  assert.equal(only!.isPrivate, true);
  assert.equal(anyPrivate(useRunningDownloads.getState().running), true);
  forgetRunningDownloads();
});

const failure = (id: string, seen = false, isPrivate = false) => ({ id, pageId: "t0", url: "https://files.example/a.pdf", fileName: `${id}.pdf`, reason: "The site didn’t send the file.", isPrivate, retries: true, seen });
const runningRow = (id: string) => ({ id, fileName: `${id}.pdf`, bytes: 60, total: 100, fraction: 0.6, isQueued: false, isPrivate: false, firstSeen: 0 });

test("the slot shows the ring while anything runs, then an unseen failure's warning, then a finished check, else nothing", () => {
  assert.equal(downloadSlot(false, [], null, []).kind, "none");
  assert.equal(downloadSlot(true, [runningRow("1")], null, [failure("2")]).kind, "ring");
  assert.equal(downloadSlot(false, [runningRow("1")], { serial: 1, isPrivate: false }, [failure("2")]).kind, "warning");
  assert.equal(downloadSlot(false, [], { serial: 1, isPrivate: false }, [failure("2", true)]).kind, "done");
  assert.equal(downloadSlot(false, [], null, [failure("2", true)]).kind, "none");
});

test("the slot is spoken by what it shows, and finishing and failing are each announced once per event", () => {
  assert.equal(slotLabel(downloadSlot(true, [runningRow("1")], null, [])), "Downloads, 1 in progress, 60%");
  assert.equal(slotLabel(downloadSlot(false, [], { serial: 3, isPrivate: false }, [])), "Download finished");
  assert.equal(slotLabel(downloadSlot(false, [], null, [failure("a")])), "1 download failed");
  assert.equal(slotLabel(downloadSlot(false, [], null, [failure("a"), failure("b")])), "2 downloads failed");
  assert.equal(failedDownloadsLabel(1), "1 download failed");
  assert.equal(slotAnnouncement(downloadSlot(true, [runningRow("1")], null, [])), null);
  assert.deepEqual(slotAnnouncement(downloadSlot(false, [], { serial: 3, isPrivate: false }, [])), { key: "done:3", text: "Download finished" });
  assert.deepEqual(slotAnnouncement(downloadSlot(false, [], null, [failure("a")])), { key: "warning:a", text: "1 download failed" });
});

test("the slot's touch area is 44 points on iPhone and 48 dp on Android around a glyph drawn near 20", () => {
  const ios = indicatorSlop(22, "ios");
  assert.equal(22 + ios.top + ios.bottom, 44);
  assert.equal(22 + ios.left + ios.right, 44);
  const android = indicatorSlop(16, "android");
  assert.equal(16 + android.top + android.bottom, 48);
});

test("Downloads heads its groups only when more than one shows: In progress always, Failed and Downloaded beside another", () => {
  assert.deepEqual(downloadHeaders(1, 0, 3), { running: true, failed: false, files: true });
  assert.deepEqual(downloadHeaders(0, 2, 0), { running: false, failed: false, files: false });
  assert.deepEqual(downloadHeaders(0, 1, 4), { running: false, failed: true, files: true });
  assert.deepEqual(downloadHeaders(0, 0, 4), { running: false, failed: false, files: false });
});

test("the last download finishing shows the check for 1.5 s, but not when one failed alongside it or a failure is still unseen", () => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 0 });
  try {
    forgetRunningDownloads();
    forgetDownloadOutcomes();
    noteDownloadStarted("1", "a.pdf", false, 100, 0);
    noteDownloadStarted("2", "b.pdf", false, 100, 0);
    noteDownloadEnded("1");
    noteDownloadSucceeded(false);
    assert.equal(useDownloadOutcomes.getState().done, null);
    noteDownloadEnded("2");
    noteDownloadSucceeded(false);
    assert.deepEqual(useDownloadOutcomes.getState().done, { serial: 1, isPrivate: false });
    mock.timers.tick(DOWNLOAD_CHECK_MS);
    assert.equal(useDownloadOutcomes.getState().done, null);
    noteDownloadStarted("3", "c.pdf", true, 100, Date.now());
    noteDownloadStarted("4", "d.pdf", false, 100, Date.now());
    noteDownloadEnded("3");
    noteDownloadFailed(failure("3", false, true));
    noteDownloadEnded("4");
    noteDownloadSucceeded(false);
    assert.equal(useDownloadOutcomes.getState().done, null);
    markFailuresSeen();
    noteDownloadStarted("5", "e.pdf", false, 100, Date.now());
    noteDownloadEnded("5");
    noteDownloadSucceeded(false);
    assert.equal(useDownloadOutcomes.getState().done?.isPrivate, false);
    forgetPrivateFailures();
    assert.deepEqual(useDownloadOutcomes.getState().failed, []);
  } finally {
    forgetRunningDownloads();
    forgetDownloadOutcomes();
    mock.timers.reset();
  }
});

test("a failure Ardia stops showing takes its notification with it, even one trimmed off a full list, and only that one", () => {
  forgetDownloadOutcomes();
  const forgotten: string[][] = [];
  const stop = onFailuresForgotten((ids) => forgotten.push([...ids]));
  noteDownloadFailed(failure("retried"));
  forgetFailedDownload("retried");
  noteDownloadFailed(failure("again"));
  forgetFailuresOfLink({ url: "https://files.example/a.pdf", fileName: "again.pdf", isPrivate: false });
  noteDownloadFailed(failure("first"));
  noteDownloadFailed({ ...failure("second"), fileName: "first.pdf" });
  noteDownloadFailed(failure("incognito", false, true));
  forgetPrivateFailures();
  noteDownloadFailed(failure("cleared"));
  forgetDownloadOutcomes();
  assert.deepEqual(forgotten, [["retried"], ["again"], ["first"], ["incognito"], ["cleared", "second"]]);
  forgotten.length = 0;
  for (let index = 0; index < KEPT_FAILED_DOWNLOADS + 2; index++) noteDownloadFailed({ ...failure(String(index)), fileName: `${index}.pdf` });
  const newest = String(KEPT_FAILED_DOWNLOADS + 1);
  const updated = { ...failure(newest), reason: "Check your connection and try again." };
  noteDownloadFailed(updated);
  forgetFailedDownload("missing");
  assert.deepEqual(forgotten, [["0"], ["1"]]);
  assert.equal(useDownloadOutcomes.getState().failed.length, KEPT_FAILED_DOWNLOADS);
  assert.equal(useDownloadOutcomes.getState().failed[0], updated);
  forgotten.length = 0;
  stop();
  forgetDownloadOutcomes();
  assert.deepEqual(forgotten, []);
});

test("failed downloads are kept newest first, at most a session's handful, and one id once", () => {
  forgetDownloadOutcomes();
  for (let index = 0; index < KEPT_FAILED_DOWNLOADS + 3; index++) noteDownloadFailed(failure(String(index)));
  noteDownloadFailed(failure("1"));
  const ids = useDownloadOutcomes.getState().failed.map((entry) => entry.id);
  assert.equal(ids.length, KEPT_FAILED_DOWNLOADS);
  assert.equal(ids[0], "1");
  assert.equal(new Set(ids).size, ids.length);
  forgetDownloadOutcomes();
});
