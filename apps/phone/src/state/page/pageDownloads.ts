import { AccessibilityInfo, Platform } from "react-native";
import { downloads, type DownloadEvent, type DownloadProgress } from "../../platform/downloads";
import { pages, type PageEngineEvent } from "../../platform/pages";
import { loadDownloads, openLibrary, useLibrary } from "../library/store";
import { settled } from "../pages/store";
import { noteDownloadEnded, noteDownloadsReported, noteDownloadStarted, useRunningDownloads } from "../downloads/running";
import { forgetDownloadOutcomes, forgetFailedDownload, forgetFailuresOfLink, noteDownloadFailed, noteDownloadStopped, noteDownloadSucceeded, onFailuresForgotten, useDownloadOutcomes } from "../downloads/outcomes";
import { anyPrivate, downloadSlot, slotAnnouncement, type FailedDownload } from "../downloads/runningRules";
import { currentTabs, useTabs } from "../tabs/store";
import { findTab } from "../tabs/tabsState";
import { countUsage } from "../telemetry/telemetry";
import { downloadFailureWhy, downloadRetries } from "./pagePrompts";

type PageDownload = Extract<PageEngineEvent, { name: "page.download" }>;
type Finished = Extract<DownloadEvent, { name: "downloads.finished" }>;

type Tracked = {
  id: string;
  pageId: string;
  url: string;
  fileName: string;
  isPrivate: boolean;
  total: number | null;
};

type Retry = { pageId: string; url: string; fileName: string };

const tracked = new Map<string, Tracked>();
const cancelled = new Set<string>();
const retrying = new Map<string, string>();
const retries = new Map<string, Retry>();
const KEEP_RETRIES = 32;
let refusals = 0;
let askedForNotifications = false;

const retryKey = (pageId: string, url: string) => `${pageId} ${url}`;

const quietly = (call: () => Promise<unknown>) => void settled(call, undefined);

const browsingPrivately = () => useTabs.getState().incognito;

onFailuresForgotten((ids) => {
  for (const id of ids) retries.delete(id);
  quietly(() => downloads.dismissNotices(ids));
});

const downloadsShowing = () => {
  const { open, section } = useLibrary.getState();
  return open && section === "downloads";
};

export function openDownloadsAlone() {
  openLibrary("downloads", { alone: true });
}

function slotTapCount(): "download_indicator_opened" | "download_warning_opened" | null {
  if (browsingPrivately()) return null;
  const { indicatorShown, running } = useRunningDownloads.getState();
  const { done, failed } = useDownloadOutcomes.getState();
  const slot = downloadSlot(indicatorShown, running, done, failed);
  if (slot.kind === "ring") return anyPrivate(slot.rows) ? null : "download_indicator_opened";
  if (slot.kind === "done") return slot.isPrivate ? null : "download_indicator_opened";
  if (slot.kind === "warning") return slot.unseen.some((entry) => entry.isPrivate) ? null : "download_warning_opened";
  return null;
}

export function openDownloadsFromIndicator() {
  const field = slotTapCount();
  if (field) countUsage(field);
  openDownloadsAlone();
}

export function cancelDownload(id: string) {
  const download = tracked.get(id);
  const row = useRunningDownloads.getState().running.find((item) => item.id === id);
  cancelled.add(id);
  tracked.delete(id);
  noteDownloadEnded(id);
  noteDownloadStopped();
  const isPrivate = download ? download.isPrivate : row?.isPrivate !== false;
  if (!isPrivate && !browsingPrivately()) countUsage("downloads_cancelled");
  quietly(() => downloads.cancel(id));
}

export function downloadCancelledElsewhere(id: string) {
  cancelled.add(id);
  tracked.delete(id);
  noteDownloadEnded(id);
  noteDownloadStopped();
}

export async function retryDownload(id: string): Promise<boolean> {
  const retry = retries.get(id);
  if (!retry || !findTab(currentTabs(), retry.pageId)) return false;
  retries.delete(id);
  const key = retryKey(retry.pageId, retry.url);
  retrying.set(key, retry.fileName);
  const started = await settled(() => pages.download(retry.pageId, retry.url, retry.fileName || null).then(() => true), false);
  if (!started) {
    retrying.delete(key);
    if (useDownloadOutcomes.getState().failed.some((entry) => entry.id === id)) rememberRetry(id, retry);
    return false;
  }
  forgetFailedDownload(id);
  if (!browsingPrivately()) countUsage("downloads_retried");
  return true;
}

export async function downloadRetryRequested(id: string) {
  if (!(await retryDownload(id))) openDownloadsAlone();
}

export const removeFailedDownload = forgetFailedDownload;

export const failedCanRetry = (entry: FailedDownload, tabs = currentTabs()) => entry.retries && findTab(tabs, entry.pageId) !== undefined;

export function useFailedCanRetry(entry: FailedDownload) {
  return useTabs((tabs) => failedCanRetry(entry, tabs));
}

function askForNotificationsOnce() {
  if (askedForNotifications) return;
  askedForNotifications = true;
  quietly(() => downloads.askForDownloadNotifications());
}

export async function refreshRunningDownloads() {
  const reported = await settled(() => downloads.active(), []);
  noteDownloadsReported(reported);
}

function rememberRetry(id: string, retry: Retry) {
  retries.set(id, retry);
  while (retries.size > KEEP_RETRIES) retries.delete(retries.keys().next().value as string);
}

function recordFailure(entry: Omit<FailedDownload, "seen">) {
  if (entry.retries) rememberRetry(entry.id, { pageId: entry.pageId, url: entry.url, fileName: entry.fileName });
  else retries.delete(entry.id);
  noteDownloadFailed({ ...entry, seen: downloadsShowing() });
}

export function downloadStarted(event: PageDownload) {
  if (event.downloadId === null) {
    if (!event.isPrivate) countUsage("downloads_refused");
    refusals += 1;
    const failure = event.failure ?? null;
    recordFailure({
      id: `refused:${refusals}`,
      pageId: event.pageId,
      url: event.url,
      fileName: event.fileName,
      reason: downloadFailureWhy(failure),
      isPrivate: event.isPrivate,
      retries: downloadRetries(failure, event.url, event.isPrivate),
    });
    return;
  }
  const id = event.downloadId;
  forgetFailuresOfLink(event);
  const again = retrying.get(retryKey(event.pageId, event.url));
  if (again !== undefined) retrying.delete(retryKey(event.pageId, event.url));
  const download: Tracked = {
    id,
    pageId: event.pageId,
    url: event.url,
    fileName: again || event.fileName,
    isPrivate: event.isPrivate,
    total: event.contentLength !== null && event.contentLength > 0 ? event.contentLength : null,
  };
  tracked.set(id, download);
  askForNotificationsOnce();
  noteDownloadStarted(id, download.fileName, download.isPrivate, download.total);
}

export function downloadsProgressed(list: readonly DownloadProgress[]) {
  for (const progress of list) {
    const download = tracked.get(progress.id);
    if (download && progress.total !== null && progress.total > 0) download.total = progress.total;
  }
  noteDownloadsReported(list.filter((progress) => !cancelled.has(progress.id)));
}

function claim(event: Finished): Tracked | null {
  const found = event.id ? (tracked.get(event.id) ?? null) : ([...tracked.values()].find((download) => download.fileName === event.fileName) ?? null);
  if (event.id) noteDownloadEnded(event.id);
  if (!found) return null;
  tracked.delete(found.id);
  noteDownloadEnded(found.id);
  return found;
}

function failed(event: Finished, download: Tracked | null) {
  const isPrivate = download ? download.isPrivate : event.isPrivate !== false;
  recordFailure({
    id: download?.id ?? event.id ?? `failed:${event.fileName}`,
    pageId: download?.pageId ?? "",
    url: download?.url ?? "",
    fileName: download?.fileName || event.fileName || "",
    reason: downloadFailureWhy(event.failure),
    isPrivate,
    retries: download !== null && downloadRetries(event.failure, download.url, download.isPrivate),
  });
}

export function downloadFinished(event: Finished) {
  if (event.id && cancelled.has(event.id)) {
    cancelled.delete(event.id);
    tracked.delete(event.id);
    noteDownloadEnded(event.id);
    noteDownloadStopped();
    return;
  }
  const download = claim(event);
  if (download ? !download.isPrivate : event.isPrivate === false) countUsage(event.failure ? "downloads_failed" : "downloads_saved");
  if (event.failure) {
    failed(event, download);
    return;
  }
  noteDownloadSucceeded(download ? download.isPrivate : event.isPrivate !== false);
  if (useLibrary.getState().open) void loadDownloads();
}

export function downloadDropped(event: Finished) {
  if (event.id) cancelled.delete(event.id);
  claim(event);
  noteDownloadStopped();
}

export function forgetPageDownloads() {
  tracked.clear();
  cancelled.clear();
  retrying.clear();
  retries.clear();
  refusals = 0;
  askedForNotifications = false;
  announced = null;
  forgetDownloadOutcomes();
}

let announced: string | null = null;

function announceSlot() {
  const { indicatorShown, running } = useRunningDownloads.getState();
  const { done, failed } = useDownloadOutcomes.getState();
  const said = slotAnnouncement(downloadSlot(indicatorShown, running, done, failed));
  if (!said || said.key === announced) return;
  announced = said.key;
  if (Platform.OS === "ios") AccessibilityInfo.announceForAccessibility(said.text);
}

let watching = false;

export function watchDownloadSlot() {
  if (watching) return;
  watching = true;
  useRunningDownloads.subscribe(announceSlot);
  useDownloadOutcomes.subscribe(announceSlot);
}
