import Foundation

public enum PageMediaDeparture {
  public struct Frame: Hashable, Sendable {
    public var pageID: String
    public var token: String

    public init(pageID: String, token: String) {
      self.pageID = pageID
      self.token = token
    }
  }

  public struct Order: Equatable, Sendable {
    public var frame: Frame
    public var sparesPicked: Bool
    public var sparesFullscreen: Bool
    public var leftAt: Int = 0

    public var argument: Int { (sparesPicked ? 1 : 0) | (sparesFullscreen ? 2 : 0) }
  }

  public static func orders(_ frames: [Frame], keepsPlaying: Bool, pictureInPictureSupported: Bool, floating: Frame?, floatAccepted: Bool) -> [Order] {
    guard !keepsPlaying else { return [] }
    var seen = Set<Frame>()
    return frames.filter { seen.insert($0).inserted }.map { frame in
      Order(frame: frame, sparesPicked: frame == floating && floatAccepted, sparesFullscreen: pictureInPictureSupported)
    }
  }

  public static let mostPausedPerFrame = 1000

  public static func clock(uptime: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Int {
    let milliseconds = (uptime * 1000).rounded(.down)
    return milliseconds.isFinite && milliseconds > 0 ? Int(min(milliseconds, 9_000_000_000_000)) : 0
  }

  public static func returns(reporting: [Frame], unconfirmed: Set<Frame>, departure: Int) -> [(frame: Frame, undo: Int)] {
    var seen = Set<Frame>()
    let undo = max(departure, 0)
    let all = reporting + unconfirmed.sorted { ($0.pageID, $0.token) < ($1.pageID, $1.token) }
    return all.filter { seen.insert($0).inserted }.map { ($0, unconfirmed.contains($0) ? undo : 0) }
  }

  public static func pausedCount(_ answer: Any?, most: Int = mostPausedPerFrame) -> Int {
    guard let number = answer as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return 0 }
    let value = number.doubleValue
    guard value.isFinite, value >= 1 else { return 0 }
    return Int(min(value.rounded(.down), Double(max(most, 0))))
  }

  public static func followUp(_ frames: [Frame], keepsPlaying: Bool, spared: Bool) -> [Order] {
    guard !keepsPlaying, spared else { return [] }
    var seen = Set<Frame>()
    return frames.filter { seen.insert($0).inserted }.map { Order(frame: $0, sparesPicked: false, sparesFullscreen: false) }
  }
}
