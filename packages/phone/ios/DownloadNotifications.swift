import ActivityKit
import ArdiaBrowser
import Darwin
import Foundation
import UIKit
import UserNotifications

@MainActor
public final class DownloadNotifications: NSObject {
  public static let shared = DownloadNotifications()

  static let doneCategory = "ardia.download.done"
  static let failedCategory = "ardia.download.failed"
  static let retryCategory = "ardia.download.failed.retry"
  static let retryAction = "ardia.download.retry"
  static let opened = "download_notifications_opened"
  static let cancels = "download_notification_cancels"
  private static let askedKey = "ardia.downloadNotifications.asked"
  private static let fileTag = "com.ardia.download-id"
  private static let minimumGap: TimeInterval = 1
  private static let heartbeat: TimeInterval = 10
  private static let staleAfter: TimeInterval = 30
  private static let previewDeadline: Duration = .seconds(4)

  private struct Running {
    let attributes: DownloadActivityAttributes
    let url: URL?
    var total: Int64?
    var step: Int64 = .min
    var bytes: Int64 = -1
    var updated = Date.distantPast
    var activity: Activity<DownloadActivityAttributes>?
  }

  private var running: [UUID: Running] = [:]
  private let posting = DownloadNoticePosting()
  private var finishing = 0
  private var starts = 0
  private var background: UIBackgroundTaskIdentifier = .invalid
  private var activeObserver: NSObjectProtocol?

  public func adopt() {
    let center = UNUserNotificationCenter.current()
    center.delegate = self
    let retry = UNNotificationAction(identifier: Self.retryAction, title: "Retry", options: [.foreground])
    center.setNotificationCategories([
      UNNotificationCategory(identifier: Self.doneCategory, actions: [], intentIdentifiers: []),
      UNNotificationCategory(identifier: Self.failedCategory, actions: [], intentIdentifiers: []),
      UNNotificationCategory(identifier: Self.retryCategory, actions: [retry], intentIdentifiers: []),
    ])
    for activity in Activity<DownloadActivityAttributes>.activities { Self.end(activity) }
    let retryCategory = Self.retryCategory
    center.getDeliveredNotifications { delivered in
      let ids = delivered.map(\.request).filter { $0.identifier.hasPrefix("ardia-download-") && $0.content.categoryIdentifier == retryCategory }.map(\.identifier)
      if !ids.isEmpty { center.removeDeliveredNotifications(withIdentifiers: ids) }
    }
    activeObserver = NotificationCenter.default.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
      MainActor.assumeIsolated { self?.returned() }
    }
  }

  static func askOnce() async -> Bool {
    let defaults = UserDefaults.standard
    guard await UNUserNotificationCenter.current().notificationSettings().authorizationStatus == .notDetermined, !defaults.bool(forKey: askedKey) else { return false }
    defaults.set(true, forKey: askedKey)
    return (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert])) ?? false
  }

  func started(_ start: DownloadStart, isPrivate: Bool) {
    starts += 1
    let attributes = DownloadActivityAttributes(
      downloadID: start.id.uuidString,
      title: isPrivate ? DownloadNotices.privateTitle : DownloadNotices.name(start.fileName),
      site: isPrivate ? nil : DownloadNotices.host(start.url),
      isPrivate: isPrivate
    )
    var entry = Running(attributes: attributes, url: start.url, total: start.contentLength)
    for ended in Activity<DownloadActivityAttributes>.activities where ended.activityState == .ended { Self.end(ended) }
    if ActivityAuthorizationInfo().areActivitiesEnabled {
      let content = ActivityContent(state: Self.state(bytes: 0, total: start.contentLength, isPrivate: isPrivate), staleDate: Date().addingTimeInterval(Self.staleAfter))
      entry.activity = try? Activity.request(attributes: attributes, content: content)
      entry.step = DownloadNotices.step(bytes: 0, total: start.contentLength)
      entry.bytes = 0
      entry.updated = Date()
    }
    running[start.id] = entry
    holdBackground()
  }

  func progressed(_ list: [DownloadProgressInfo]) {
    let now = Date()
    for item in list {
      guard var entry = running[item.id], let activity = entry.activity else { continue }
      if let total = item.total, total > 0 { entry.total = total }
      let step = DownloadNotices.step(bytes: item.bytes, total: entry.total)
      let since = now.timeIntervalSince(entry.updated)
      guard since >= Self.minimumGap, step != entry.step || (since >= Self.heartbeat && item.bytes != entry.bytes) else { continue }
      entry.step = step
      entry.bytes = item.bytes
      entry.updated = now
      running[item.id] = entry
      let content = ActivityContent(state: Self.state(bytes: item.bytes, total: entry.total, isPrivate: entry.attributes.isPrivate), staleDate: now.addingTimeInterval(Self.staleAfter))
      Task { await activity.update(content) }
    }
  }

  func finished(_ outcome: DownloadOutcome, id: UUID) {
    guard let entry = running.removeValue(forKey: id) else {
      releaseBackgroundWhenIdle()
      return
    }
    guard !entry.attributes.isPrivate else {
      endHoldingBackground([entry.activity].compactMap(\.self))
      return
    }
    let content = UNMutableNotificationContent()
    content.interruptionLevel = .passive
    content.threadIdentifier = "ardia.downloads"
    content.userInfo = ["download": id.uuidString]
    let final: DownloadActivityAttributes.ContentState
    switch outcome {
    case .finished(let url):
      Self.tag(url, id: id.uuidString)
      let size = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? entry.total
      content.title = DownloadNotices.completeTitle
      content.body = DownloadNotices.doneText(fileName: url.lastPathComponent, size: size)
      content.categoryIdentifier = Self.doneCategory
      final = .init(bytes: 0, total: nil, phase: .done, detail: DownloadNotices.completeTitle)
    case .failed(let fileName, let reason):
      let title = DownloadNotices.failedTitle(fileName)
      content.title = title
      content.body = DownloadNotices.failureWhy[reason] ?? ""
      content.categoryIdentifier = DownloadNotices.retries(reason, url: entry.url, isPrivate: false) ? Self.retryCategory : Self.failedCategory
      final = .init(bytes: 0, total: nil, phase: .failed, detail: title)
    }
    let request = UNNotificationRequest(identifier: Self.identifier(id.uuidString), content: content, trigger: nil)
    let activity = entry.activity
    let startsThen = starts
    posting.begin(id)
    finishing += 1
    Task {
      let posted = await posting.post(id, add: { await Self.post(request) }, remove: Self.remove)
      let lingers = posted == false && startsThen == starts
      await activity?.end(ActivityContent(state: final, staleDate: nil), dismissalPolicy: lingers ? .default : .immediate)
      if lingers, startsThen != starts { await activity?.end(nil, dismissalPolicy: .immediate) }
      finishing -= 1
      releaseBackgroundWhenIdle()
    }
  }

  func cancel(_ id: UUID) {
    let tracked = running.removeValue(forKey: id)
    let ending = tracked.map { [$0.activity].compactMap(\.self) } ?? Activity<DownloadActivityAttributes>.activities.filter { $0.attributes.downloadID == id.uuidString }
    dismiss([id])
    finishing += 1
    PhonePages.shared.engine.downloads.cancel(id)
    finishing -= 1
    endHoldingBackground(ending)
  }

  public func cancelFromActivity(_ downloadID: String) {
    guard let id = UUID(uuidString: downloadID) else { return }
    let isPrivate = running[id]?.attributes.isPrivate ?? true
    PhonePages.shared.downloadSink?(["name": "downloads.cancelled", "id": downloadID])
    cancel(id)
    if !isPrivate { PendingCounts.add(Self.cancels) }
  }

  func endPrivateSession() {
    let ending = running.filter { $0.value.attributes.isPrivate }
    for id in ending.keys { running[id] = nil }
    endHoldingBackground(ending.values.compactMap(\.activity))
  }

  static func openNotified(_ downloadID: String) async -> Bool {
    guard !downloadID.isEmpty else { return false }
    let urls = (try? FileManager.default.contentsOfDirectory(at: DownloadedFiles.directory, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
    guard let file = urls.first(where: { idOfFile($0)?.uuidString == downloadID }) else { return false }
    guard await DownloadedFiles.previewShown(file.absoluteString, within: previewDeadline) else { return false }
    PendingCounts.add(opened)
    return true
  }

  private func returned() {
    guard !running.isEmpty else { return }
    holdBackground()
  }

  private func respond(action: String, downloadID: String) {
    if action == Self.retryAction {
      if let id = UUID(uuidString: downloadID) { dismiss([id]) }
      PhonePages.shared.downloadSink?(["name": "downloads.retryRequested", "id": downloadID])
      return
    }
    guard action == UNNotificationDefaultActionIdentifier else { return }
    PhoneSystemLinks.shared.openDownload(downloadID)
  }

  private func endHoldingBackground(_ activities: [Activity<DownloadActivityAttributes>]) {
    finishing += 1
    Task {
      for activity in activities { await activity.end(nil, dismissalPolicy: .immediate) }
      finishing -= 1
      releaseBackgroundWhenIdle()
    }
  }

  private func holdBackground() {
    guard background == .invalid else { return }
    background = UIApplication.shared.beginBackgroundTask(withName: "Ardia downloads") { [weak self] in
      MainActor.assumeIsolated { self?.releaseBackground() }
    }
  }

  private func releaseBackgroundWhenIdle() {
    if running.isEmpty, finishing == 0 { releaseBackground() }
  }

  private func releaseBackground() {
    guard background != .invalid else { return }
    UIApplication.shared.endBackgroundTask(background)
    background = .invalid
  }

  private static func state(bytes: Int64, total: Int64?, isPrivate: Bool) -> DownloadActivityAttributes.ContentState {
    guard isPrivate else { return .init(bytes: bytes, total: total) }
    let step = DownloadNotices.step(bytes: bytes, total: total)
    return step < 0 ? .init(bytes: 0, total: nil) : .init(bytes: step, total: DownloadNotices.progressSteps)
  }

  private static func identifier(_ id: String) -> String { "ardia-download-\(id)" }

  func dismiss(_ ids: [UUID]) {
    posting.dismiss(ids, remove: Self.remove)
  }

  private static func remove(_ ids: [UUID]) {
    let identifiers = ids.map { identifier($0.uuidString) }
    let center = UNUserNotificationCenter.current()
    center.removePendingNotificationRequests(withIdentifiers: identifiers)
    center.removeDeliveredNotifications(withIdentifiers: identifiers)
  }

  private static func inode(_ url: URL) -> UInt64? {
    (try? FileManager.default.attributesOfItem(atPath: url.path(percentEncoded: false))[.systemFileNumber] as? NSNumber)?.uint64Value
  }

  private static func tagValue(_ id: String, inode: UInt64?) -> String? {
    inode.map { "\(id):\($0)" }
  }

  static func idOfFile(_ url: URL) -> UUID? {
    guard let tag = tagOf(url), let separator = tag.firstIndex(of: ":"),
          let id = UUID(uuidString: String(tag[..<separator])), tag == tagValue(id.uuidString, inode: inode(url)) else { return nil }
    return id
  }

  @discardableResult
  private static func tag(_ url: URL, id: String) -> Bool {
    guard let text = tagValue(id, inode: inode(url)) else { return false }
    let value = Array(text.utf8)
    return url.withUnsafeFileSystemRepresentation { path in
      path.map { setxattr($0, fileTag, value, value.count, 0, 0) == 0 } ?? false
    }
  }

  private static func tagOf(_ url: URL) -> String? {
    url.withUnsafeFileSystemRepresentation { path -> String? in
      guard let path else { return nil }
      var buffer = [UInt8](repeating: 0, count: 96)
      let count = getxattr(path, fileTag, &buffer, buffer.count, 0, 0)
      return count > 0 ? String(decoding: buffer.prefix(count), as: UTF8.self) : nil
    }
  }

  private static func end(_ activity: Activity<DownloadActivityAttributes>?) {
    guard let activity else { return }
    Task { await activity.end(nil, dismissalPolicy: .immediate) }
  }

  private static func post(_ request: UNNotificationRequest) async -> Bool {
    let center = UNUserNotificationCenter.current()
    let status = await center.notificationSettings().authorizationStatus
    guard status == .authorized || status == .provisional else { return false }
    return (try? await center.add(request)) != nil
  }
}

extension DownloadNotifications: UNUserNotificationCenterDelegate {
  public nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
    [.list]
  }

  public nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
    guard let downloadID = response.notification.request.content.userInfo["download"] as? String else { return }
    let action = response.actionIdentifier
    await MainActor.run { self.respond(action: action, downloadID: downloadID) }
  }
}
