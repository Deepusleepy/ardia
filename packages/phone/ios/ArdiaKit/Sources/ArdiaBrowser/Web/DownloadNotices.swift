import Foundation
#if os(iOS) && canImport(ActivityKit)
import ActivityKit
#endif

public struct DownloadActivityAttributes: Codable, Hashable, Sendable {
  public enum Phase: String, Codable, Hashable, Sendable {
    case running
    case done
    case failed
  }

  public struct ContentState: Codable, Hashable, Sendable {
    public var bytes: Int64
    public var total: Int64?
    public var phase: Phase
    public var detail: String?

    public init(bytes: Int64, total: Int64?, phase: Phase = .running, detail: String? = nil) {
      self.bytes = bytes
      self.total = total
      self.phase = phase
      self.detail = detail
    }

    public var fraction: Double? {
      guard let total, total > 0 else { return nil }
      return min(max(Double(bytes) / Double(total), 0), 1)
    }
  }

  public var downloadID: String
  public var title: String
  public var site: String?
  public var isPrivate: Bool

  public init(downloadID: String, title: String, site: String?, isPrivate: Bool) {
    self.downloadID = downloadID
    self.title = title
    self.site = site
    self.isPrivate = isPrivate
  }
}

#if os(iOS) && canImport(ActivityKit)
extension DownloadActivityAttributes: ActivityAttributes {}
#endif

@MainActor
public final class DownloadNoticePosting {
  private var pending: [UUID: Bool] = [:]

  public init() {}

  public func begin(_ id: UUID) {
    pending[id] = true
  }

  public func dismiss(_ ids: [UUID], remove: ([UUID]) -> Void) {
    for id in ids where pending[id] != nil { pending[id] = false }
    if !ids.isEmpty { remove(ids) }
  }

  public func post(_ id: UUID, add: () async -> Bool, remove: ([UUID]) -> Void) async -> Bool? {
    guard pending[id] == true else {
      pending[id] = nil
      return nil
    }
    let posted = await add()
    guard pending.removeValue(forKey: id) == true else {
      remove([id])
      return nil
    }
    return posted
  }
}

public enum DownloadNotices {
  public static let privateTitle = "Incognito download"
  public static let completeTitle = "Download complete"
  public static let progressSteps: Int64 = 100

  public static let failureWhy: [DownloadFailure: String] = [
    .network: "Check your connection and try again.",
    .server: "The site didn’t send the file.",
    .tooManyRedirects: "The site kept redirecting.",
    .unsupported: "Ardia can’t save this kind of link.",
    .storage: "Ardia couldn’t write it to Downloads.",
    .noSpace: "Your phone is out of space.",
  ]

  private static let retryable: Set<DownloadFailure> = [.network, .server, .storage]

  public static func name(_ fileName: String) -> String {
    let trimmed = fileName.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? "Download" : trimmed
  }

  public static func failedTitle(_ fileName: String) -> String {
    let trimmed = fileName.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? "Couldn’t download the file" : "Couldn’t download \(trimmed)"
  }

  public static func host(_ url: URL?) -> String? {
    guard let url, ["http", "https"].contains(url.scheme?.lowercased() ?? ""), var host = url.host(percentEncoded: false)?.lowercased(), !host.isEmpty else { return nil }
    if host.hasPrefix("www.") { host.removeFirst(4) }
    return host.isEmpty ? nil : host
  }

  public static func retries(_ failure: DownloadFailure, url: URL?, isPrivate: Bool) -> Bool {
    !isPrivate && retryable.contains(failure) && ["http", "https"].contains(url?.scheme?.lowercased() ?? "")
  }

  public static func sizeText(_ bytes: Int64) -> String {
    ByteCountFormatter.string(fromByteCount: max(bytes, 0), countStyle: .file)
  }

  public static func progressText(_ state: DownloadActivityAttributes.ContentState) -> String {
    guard let total = state.total, total > 0 else { return sizeText(state.bytes) }
    return "\(sizeText(min(state.bytes, total))) of \(sizeText(total))"
  }

  public static func doneText(fileName: String, size: Int64?) -> String {
    [name(fileName), size.flatMap { $0 > 0 ? sizeText($0) : nil }].compactMap(\.self).joined(separator: " · ")
  }

  public static func step(bytes: Int64, total: Int64?) -> Int64 {
    guard let total, total > 0 else { return -1 - max(bytes, 0) / 1_000_000 }
    return Int64(Double(min(max(bytes, 0), total)) / Double(total) * Double(progressSteps))
  }
}
