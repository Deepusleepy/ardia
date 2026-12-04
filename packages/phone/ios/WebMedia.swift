import ArdiaBrowser
import AVKit
import UIKit
import WebKit

@MainActor
final class WebMedia {
  enum Outcome: String {
    case floated
    case keptPlaying
    case playingInBackground
    case resumeRefused
    case pausedOnLeaving
    case answerLate
    case departureUndone
    case departureUndoRefused
    case returnedToTab
  }

  struct Frame {
    var report: PageMediaReport
    var frame: WKFrameInfo
    var updatedAt: TimeInterval
    var startedAt: TimeInterval
    var startedWallMs: Double
    var pausedAt: TimeInterval?
  }

  struct KnownFrame {
    var frame: WKFrameInfo
    var at: TimeInterval
  }

  static let keptPlayingCheck: TimeInterval = 5
  static let playbackAnswerLimit: TimeInterval = 1
  static let fullScreenFloatGrace: TimeInterval = 1.5
  static let framesPerPage = 8
  static let knownFramesPerPage = 16
  static let defaultsKey = "media.settings"

  private(set) var settings: PageMediaSettings
  private var frames: [String: [String: Frame]] = [:]
  private var known: [String: [String: KnownFrame]] = [:]
  private var retentionCheck = 0
  private var answeredSince: [String: TimeInterval] = [:]
  static let answerWindow: TimeInterval = 3
  private var sent: [String: Sent] = [:]

  struct Sent: Equatable {
    var report: PageMediaReport?
    var startedAt: TimeInterval
    var isPrivate: Bool
  }
  private var returning = PictureInPictureReturn()
  private var observers: [NSObjectProtocol] = []
  private var departure = 0
  private var lastDeparture: (departure: Int, run: PageMediaDepartureRun)?
  private var undoneCounted: [String: Int] = [:]
  private var undoRefusedCounted: [String: Int] = [:]
  private var inBackground = false
  private var away = false
  private var leftWhilePlaying = false
  private var leftPlaying: [PageMediaDeparture.Frame] = []
  private let defaults: UserDefaults
  private let host: Host

  struct Host {
    var pageID: @MainActor (WKWebView?) -> String?
    var webView: @MainActor (String) -> WKWebView?
    var isPrivate: @MainActor (String) -> Bool
    var anyPrivateTab: @MainActor () -> Bool
    var liveWebViews: @MainActor () -> [WKWebView]
    var keepLive: @MainActor (_ audible: [String], _ paused: [String]) -> Void
    var send: @MainActor ([String: Any?]) -> Void
    var installScripts: @MainActor ([WKUserScript]) -> Void
  }

  init(defaults: UserDefaults, host: Host) {
    self.defaults = defaults
    self.host = host
    settings = Self.storedSettings(defaults)
    host.installScripts(scripts)
    let center = NotificationCenter.default
    observers.append(center.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
      MainActor.assumeIsolated { self?.willLeave() }
    })
    observers.append(center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
      MainActor.assumeIsolated { self?.left() }
    })
    observers.append(center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
      MainActor.assumeIsolated { self?.cameBack() }
    })
  }

  var scripts: [WKUserScript] {
    [WKUserScript(source: PageMediaScript.source(keepsPlaying: settings.keepsPlaying), injectionTime: .atDocumentStart, forMainFrameOnly: false, in: .page)]
  }

  func attach(to controller: WKUserContentController) {
    controller.add(WebMediaMessages(media: self), contentWorld: .page, name: PageMediaScript.handlerName)
  }

  static func storedSettings(_ defaults: UserDefaults) -> PageMediaSettings {
    guard let stored = defaults.dictionary(forKey: defaultsKey) else { return PageMediaSettings() }
    return PageMediaSettings(
      automaticPictureInPicture: stored["automaticPictureInPicture"] as? Bool ?? true,
      keepsPlaying: stored["keepsPlaying"] as? Bool ?? true,
      skipSeconds: stored["skipSeconds"] as? Int ?? PageMediaCommand.standardSkip
    )
  }

  func apply(_ next: PageMediaSettings) {
    let keepsPlayingChanged = next.keepsPlaying != settings.keepsPlaying
    settings = next
    defaults.set(["automaticPictureInPicture": next.automaticPictureInPicture, "keepsPlaying": next.keepsPlaying, "skipSeconds": next.skipSeconds], forKey: Self.defaultsKey)
    guard keepsPlayingChanged else { return }
    host.installScripts(scripts)
    let tokens = Set(known.flatMap { pageID, pageFrames in pageFrames.keys.map { "\(pageID) \($0)" } }).union(frames.flatMap { pageID, pageFrames in pageFrames.keys.map { "\(pageID) \($0)" } })
    for pair in tokens {
      let parts = pair.split(separator: " ", maxSplits: 1).map(String.init)
      run(.keepPlaying, pageID: parts[0], token: parts[1], seconds: next.keepsPlaying ? 1 : 0)
    }
  }

  static func trace(_ line: String) {
    if PhoneTestBuild.isOn { NSLog("MEDIALAB %@", line) }
  }

  nonisolated static var pictureInPictureSupported: Bool { AVPictureInPictureController.isPictureInPictureSupported() }

  func received(_ body: Any, frame: WKFrameInfo, webView: WKWebView?) {
    guard let pageID = host.pageID(webView), let message = PageMediaMessage.parse(body) else { return }
    switch message {
    case .report(let report):
      take(report, frame: frame, pageID: pageID)
    case .left(_, let outcome):
      Self.trace("left \(pageID) \(outcome.rawValue)")
      if outcome == .refused { report(.resumeRefused, pageID: pageID) }
    case .hello(let token, let keepsPlaying):
      remember(token, frame: frame, pageID: pageID)
      run(.sync, pageID: pageID, token: token, seconds: nil)
      catchUp(token, keepsPlaying: keepsPlaying, pageID: pageID)
    case .undone(_, let generation, let resumed, let refused):
      Self.trace("undone \(pageID) generation=\(generation) resumed=\(resumed) refused=\(refused)")
      if resumed > 0, generation > undoneCounted[pageID, default: 0] {
        undoneCounted[pageID] = generation
        report(.departureUndone, pageID: pageID)
      }
      if refused > 0, generation > undoRefusedCounted[pageID, default: 0] {
        undoRefusedCounted[pageID] = generation
        report(.departureUndoRefused, pageID: pageID)
      }
    case .gone(let token):
      known[pageID]?[token] = nil
      if known[pageID]?.isEmpty == true { known[pageID] = nil }
    }
  }

  private func remember(_ token: String, frame: WKFrameInfo, pageID: String) {
    var pageFrames = known[pageID] ?? [:]
    pageFrames[token] = KnownFrame(frame: frame, at: ProcessInfo.processInfo.systemUptime)
    if pageFrames.count > Self.knownFramesPerPage, let oldest = pageFrames.min(by: { $0.value.at < $1.value.at })?.key { pageFrames[oldest] = nil }
    known[pageID] = pageFrames
  }

  private func catchUp(_ token: String, keepsPlaying: Bool?, pageID: String) {
    guard let keepsPlaying, keepsPlaying != settings.keepsPlaying else { return }
    Self.trace("catchUp \(pageID) \(token) keepsPlaying=\(settings.keepsPlaying)")
    run(.keepPlaying, pageID: pageID, token: token, seconds: settings.keepsPlaying ? 1 : 0)
  }

  private func take(_ report: PageMediaReport, frame: WKFrameInfo, pageID: String) {
    Self.trace("report \(pageID) \(report.token) \(report.state.rawValue) t=\(String(format: "%.1f", report.position)) video=\(report.hasVideo) pip=\(report.inPictureInPicture) main=\(frame.isMainFrame) app=\(UIApplication.shared.applicationState.rawValue)")
    let now = ProcessInfo.processInfo.systemUptime
    let before = best(pageID)
    remember(report.token, frame: frame, pageID: pageID)
    catchUp(report.token, keepsPlaying: report.keepsPlaying, pageID: pageID)
    var pageFrames = frames[pageID] ?? [:]
    let previous = pageFrames[report.token]
    let started = report.state == .playing && (previous.map { $0.report.plays < report.plays } ?? true)
    if report.state == .none {
      pageFrames[report.token] = nil
    } else {
      let wallMs = (Date().timeIntervalSince1970 * 1000).rounded()
      let pausedAt = report.state == .playing ? nil : (previous?.report.state == report.state ? previous?.pausedAt : nil) ?? now
      pageFrames[report.token] = Frame(report: report, frame: frame, updatedAt: now, startedAt: started ? now : previous?.startedAt ?? now, startedWallMs: started ? wallMs : previous?.startedWallMs ?? wallMs, pausedAt: pausedAt)
    }
    if pageFrames.count > Self.framesPerPage, let oldest = pageFrames.min(by: { $0.value.updatedAt < $1.value.updatedAt })?.key { pageFrames[oldest] = nil }
    frames[pageID] = pageFrames.isEmpty ? nil : pageFrames
    let after = best(pageID)
    if before?.report.inPictureInPicture == true, after?.report.inPictureInPicture != true, let returnTo = returning.pictureInPictureEnded(pageID, at: now) {
      returnToTab(returnTo)
    } else if after?.report.state == .playing, after?.report.inPictureInPicture == false, let returnTo = returning.playedOnAfterEnding(pageID, at: now) {
      returnToTab(returnTo)
    }
    publish(pageID)
  }

  func best(_ pageID: String) -> Frame? {
    frames[pageID]?.values.max { a, b in
      let aPlaying = a.report.state == .playing, bPlaying = b.report.state == .playing
      if aPlaying != bPlaying { return !aPlaying }
      return aPlaying ? a.startedAt < b.startedAt : a.updatedAt < b.updatedAt
    }
  }

  private func publish(_ pageID: String) {
    let frame = best(pageID)
    let next = Sent(report: frame?.report, startedAt: frame?.startedAt ?? 0, isPrivate: host.isPrivate(pageID))
    let answersACommand = answeredSince[pageID].map { ProcessInfo.processInfo.systemUptime - $0 < Self.answerWindow } ?? false
    guard sent[pageID] != next || answersACommand, frame != nil || sent[pageID] != nil else { return }
    sent[pageID] = frame == nil ? nil : next
    host.send(payload(pageID))
    keepPlayingPagesLive()
  }

  private func payload(_ pageID: String) -> [String: Any?] {
    guard let frame = best(pageID) else { return ["name": "pages.media", "pageId": pageID, "state": "none", "isPrivate": host.isPrivate(pageID)] }
    let report = frame.report
    return [
      "name": "pages.media",
      "pageId": pageID,
      "state": report.state.rawValue,
      "hasVideo": report.hasVideo,
      "title": report.title,
      "artist": report.artist,
      "artworkUrl": report.artworkURL,
      "duration": report.duration,
      "position": report.position,
      "rate": report.rate,
      "at": Date().timeIntervalSince1970 * 1000,
      "startedAt": frame.startedWallMs,
      "canPrevious": report.canPrevious,
      "canNext": report.canNext,
      "canPictureInPicture": PhoneTestBuild.flag("ArdiaShowPictureInPictureButton") ? report.hasVideo : report.canPictureInPicture && Self.pictureInPictureSupported,
      "inPictureInPicture": report.inPictureInPicture,
      "isPrivate": host.isPrivate(pageID),
    ]
  }

  private func keepPlayingPagesLive() {
    let now = ProcessInfo.processInfo.systemUptime
    let candidates = frames.keys.compactMap { pageID in
      best(pageID).map { frame in
        PageMediaRetention.Candidate(id: pageID, audible: frame.report.state == .playing || frame.report.inPictureInPicture, startedAt: frame.startedAt, pausedAt: frame.pausedAt)
      }
    }
    let kept = PageMediaRetention.kept(candidates, now: now)
    host.keepLive(kept.audible, kept.paused)
    retentionCheck += 1
    guard let expiry = kept.nextExpiry else { return }
    let check = retentionCheck
    Task { @MainActor [weak self] in
      try? await Task.sleep(for: .seconds(max(1, expiry - now + 1)))
      guard let self, self.retentionCheck == check else { return }
      self.keepPlayingPagesLive()
    }
  }

  func forget(_ pageID: String) {
    answeredSince[pageID] = nil
    returning.forget(pageID)
    known[pageID] = nil
    guard frames.removeValue(forKey: pageID) != nil || sent[pageID] != nil else { return }
    sent[pageID] = nil
    host.send(["name": "pages.media", "pageId": pageID, "state": "none", "isPrivate": false])
    keepPlayingPagesLive()
  }

  func pageEnded(_ pageID: String) {
    known[pageID] = nil
    undoneCounted[pageID] = nil
    undoRefusedCounted[pageID] = nil
    guard frames[pageID] != nil else { return }
    frames[pageID] = nil
    publish(pageID)
  }

  func command(_ pageID: String, _ name: String, seconds: Double?) async -> Bool {
    guard let command = PageMediaCommand(rawValue: name), [.play, .pause, .skip, .previous, .next, .pictureInPicture, .leavePictureInPicture].contains(command), let frame = best(pageID) else { return false }
    if command == .pictureInPicture, !(Self.pictureInPictureSupported && frame.report.hasVideo) { return false }
    let step = command == .skip ? PageMediaCommand.skipSeconds(seconds) : nil
    if command == .skip, step == nil { return false }
    guard let (webView, frameInfo, script) = prepare(command, pageID: pageID, token: frame.report.token, seconds: step) else { return false }
    answeredSince[pageID] = ProcessInfo.processInfo.systemUptime
    let answer = try? await webView.evaluateJavaScript(script, in: frameInfo, contentWorld: .page)
    let accepted = answer as? Bool == true
    Self.trace("answer \(pageID) \(command.rawValue) \(accepted)")
    return accepted
  }

  private func prepare(_ command: PageMediaCommand, pageID: String, token: String, seconds: Int?, stamp: Int = 0, leftAt: Int = 0) -> (WKWebView, WKFrameInfo, String)? {
    Self.trace("command \(pageID) \(token) \(command.rawValue) \(seconds.map(String.init) ?? "")\(stamp > 0 ? " stamp=\(stamp)" : "")")
    guard let frame = frames[pageID]?[token]?.frame ?? known[pageID]?[token]?.frame, let webView = host.webView(pageID), let script = command.script(token: token, seconds: seconds, stamp: stamp, leftAt: leftAt) else { return nil }
    return (webView, frame, script)
  }

  @discardableResult
  private func run(_ command: PageMediaCommand, pageID: String, token: String, seconds: Int?, stamp: Int = 0) -> Bool {
    guard let (webView, frame, script) = prepare(command, pageID: pageID, token: token, seconds: seconds, stamp: stamp) else { return false }
    webView.evaluateJavaScript(script, in: frame, in: .page) { _ in }
    return true
  }

  private func willLeave() {
    departure += 1
    returning.resignedActive()
    let playing = frames.flatMap { pageID, pageFrames in pageFrames.values.filter { $0.report.state == .playing }.map { (pageID, $0) } }
    leftWhilePlaying = !playing.isEmpty
    leftPlaying = playing.map { PageMediaDeparture.Frame(pageID: $0.0, token: $0.1.report.token) }
    let departed = departure
    away = true
    let everyFrame = settings.keepsPlaying ? [] : knownFrames()
    let departing = settings.keepsPlaying ? nil : departureRun(departed, frames: everyFrame)
    lastDeparture = departing.map { (departed, $0) }
    if let run = departing {
      Task { @MainActor in
        await run.firstPass(everyFrame, floating: nil, pictureInPictureSupported: Self.pictureInPictureSupported) { _ in false }
      }
    } else {
      for (pageID, frame) in playing { run(.leave, pageID: pageID, token: frame.report.token, seconds: nil) }
    }
    let spared = Self.pictureInPictureSupported
    guard let departing, spared else { return }
    Task { @MainActor [weak self] in
      try? await Task.sleep(for: .seconds(Self.fullScreenFloatGrace))
      guard let self, departing.isCurrent else { return }
      await departing.run(PageMediaDeparture.followUp(everyFrame, keepsPlaying: self.settings.keepsPlaying, spared: spared))
    }
  }

  private func departureRun(_ departed: Int, frames departing: [PageMediaDeparture.Frame]) -> PageMediaDepartureRun {
    var privacy: [String: Bool] = [:]
    for frame in departing { privacy[frame.pageID] = host.isPrivate(frame.pageID) }
    return PageMediaDepartureRun(privacy: privacy, hooks: .init(
      stillAway: { [weak self] in
        guard let self else { return false }
        return self.departure == departed && self.away && !self.settings.keepsPlaying
      },
      knows: { [weak self] frame in
        guard let self else { return false }
        return self.frames[frame.pageID]?[frame.token] != nil || self.known[frame.pageID]?[frame.token] != nil
      },
      depart: { [weak self] order in
        guard let self else { return 0 }
        let paused = PageMediaDeparture.pausedCount(await self.answer(.depart, pageID: order.frame.pageID, token: order.frame.token, seconds: order.argument, stamp: departed, leftAt: order.leftAt))
        Self.trace("departed \(order.frame.pageID) \(order.frame.token) paused=\(paused)")
        return paused
      },
      counted: { [weak self] pageID, isPrivate in self?.report(.pausedOnLeaving, isPrivate: isPrivate, pageID: pageID) },
      late: { [weak self] pageID, isPrivate in self?.report(.answerLate, isPrivate: isPrivate, pageID: pageID) }
    ))
  }

  private func knownFrames() -> [PageMediaDeparture.Frame] {
    let reporting = frames.flatMap { pageID, pageFrames in pageFrames.keys.map { PageMediaDeparture.Frame(pageID: pageID, token: $0) } }
    let announced = known.flatMap { pageID, pageFrames in pageFrames.keys.map { PageMediaDeparture.Frame(pageID: pageID, token: $0) } }
    return reporting + announced
  }

  private func answer(_ command: PageMediaCommand, pageID: String, token: String, seconds: Int?, stamp: Int = 0, leftAt: Int = 0) async -> Any? {
    guard let (webView, frame, script) = prepare(command, pageID: pageID, token: token, seconds: seconds, stamp: stamp, leftAt: leftAt) else { return nil }
    return try? await webView.evaluateJavaScript(script, in: frame, contentWorld: .page)
  }

  private func left() {
    inBackground = true
    if settings.keepsPlaying {
      for frame in leftPlaying { run(.leave, pageID: frame.pageID, token: frame.token, seconds: nil) }
    }
    let departed = departure
    let floated = WebVideoFloat.isPresentingWebVideo || frames.values.contains { $0.values.contains { $0.report.inPictureInPicture } }
    if floated { report(.floated, pageID: nil) }
    guard floated || leftWhilePlaying else { return }
    Task { @MainActor [weak self] in
      try? await Task.sleep(for: .seconds(Self.keptPlayingCheck))
      guard let self, self.departure == departed, UIApplication.shared.applicationState == .background,
            await Self.anyPlaying(self.host.liveWebViews()),
            self.departure == departed, UIApplication.shared.applicationState == .background,
            self.frames.values.contains(where: { $0.values.contains { $0.report.state == .playing } }) else { return }
      self.report(floated ? .keptPlaying : .playingInBackground, pageID: nil)
    }
  }

  private func cameBack() {
    inBackground = false
    away = false
    let now = ProcessInfo.processInfo.systemUptime
    let reporting = frames.flatMap { pageID, pageFrames in pageFrames.keys.map { PageMediaDeparture.Frame(pageID: pageID, token: $0) } }
    let undone = lastDeparture.flatMap { $0.departure == departure ? $0.run.unconfirmed : nil } ?? []
    for (frame, undo) in PageMediaDeparture.returns(reporting: reporting, unconfirmed: undone, departure: departure) {
      run(.returned, pageID: frame.pageID, token: frame.token, seconds: nil, stamp: undo)
    }
    lastDeparture = nil
    if let returnTo = returning.becameActive(at: now) { returnToTab(returnTo) }
  }

  private func returnToTab(_ pageID: String) {
    report(.returnedToTab, pageID: pageID)
    host.send(["name": "pages.mediaReturn", "pageId": pageID])
  }

  private func report(_ outcome: Outcome, pageID: String?) {
    report(outcome, isPrivate: pageID.map(host.isPrivate) ?? (host.anyPrivateTab() || frames.keys.contains(where: host.isPrivate)), pageID: pageID)
  }

  private func report(_ outcome: Outcome, isPrivate: Bool, pageID: String?) {
    Self.trace("outcome \(outcome.rawValue) page=\(pageID ?? "none") private=\(isPrivate)")
    host.send(["name": "pages.webVideo", "outcome": outcome.rawValue, "isPrivate": isPrivate])
  }

  private static func anyPlaying(_ webViews: [WKWebView]) async -> Bool {
    for webView in webViews where await isPlaying(webView) { return true }
    return false
  }

  private static func isPlaying(_ webView: WKWebView) async -> Bool {
    await withCheckedContinuation { continuation in
      let answer = PageMediaFirstAnswer(continuation)
      webView.requestMediaPlaybackState { state in
        MainActor.assumeIsolated { answer.give(state == .playing) }
      }
      DispatchQueue.main.asyncAfter(deadline: .now() + playbackAnswerLimit) {
        MainActor.assumeIsolated { answer.give(false) }
      }
    }
  }
}
