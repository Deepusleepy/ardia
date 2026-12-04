import Foundation

@MainActor
public final class PageMediaDepartureRun {
  public struct Hooks {
    public var stillAway: @MainActor () -> Bool
    public var knows: @MainActor (PageMediaDeparture.Frame) -> Bool
    public var depart: @MainActor (PageMediaDeparture.Order) async -> Int
    public var counted: @MainActor (_ pageID: String, _ isPrivate: Bool) -> Void
    public var late: @MainActor (_ pageID: String, _ isPrivate: Bool) -> Void

    public init(stillAway: @escaping @MainActor () -> Bool, knows: @escaping @MainActor (PageMediaDeparture.Frame) -> Bool, depart: @escaping @MainActor (PageMediaDeparture.Order) async -> Int, counted: @escaping @MainActor (_ pageID: String, _ isPrivate: Bool) -> Void, late: @escaping @MainActor (_ pageID: String, _ isPrivate: Bool) -> Void = { _, _ in }) {
      self.stillAway = stillAway
      self.knows = knows
      self.depart = depart
      self.counted = counted
      self.late = late
    }
  }

  public static let answerLimit: Duration = .milliseconds(500)

  public typealias Timer = @MainActor (Duration) async -> Void

  public static let sleeping: Timer = { limit in try? await Task.sleep(for: limit) }

  private enum Answer: Sendable {
    case paused(Int)
    case unsent
    case late
  }

  private let hooks: Hooks
  private let privacy: [String: Bool]
  private let answerLimit: Duration
  private let timer: Timer
  public let leftAt: Int
  private var countedPages = Set<String>()
  private var latePages = Set<String>()
  public private(set) var unconfirmed = Set<PageMediaDeparture.Frame>()

  public init(privacy: [String: Bool], answerLimit: Duration = PageMediaDepartureRun.answerLimit, timer: @escaping Timer = PageMediaDepartureRun.sleeping, leftAt: Int = PageMediaDeparture.clock(), hooks: Hooks) {
    self.leftAt = leftAt
    self.privacy = privacy
    self.answerLimit = answerLimit
    self.timer = timer
    self.hooks = hooks
  }

  public var isCurrent: Bool { hooks.stillAway() }

  @discardableResult
  public func firstPass(_ frames: [PageMediaDeparture.Frame], floating: PageMediaDeparture.Frame?, pictureInPictureSupported: Bool, float: @escaping @MainActor (PageMediaDeparture.Frame) async -> Bool) async -> Int {
    guard let floating else {
      return await run(PageMediaDeparture.orders(frames, keepsPlaying: false, pictureInPictureSupported: pictureInPictureSupported, floating: nil, floatAccepted: false))
    }
    let others = start(PageMediaDeparture.orders(frames.filter { $0 != floating }, keepsPlaying: false, pictureInPictureSupported: pictureInPictureSupported, floating: nil, floatAccepted: false))
    let accepted = isCurrent ? await first(otherwise: false) { self.isCurrent ? await float(floating) : false } : false
    let own = frames.contains(floating) ? start(PageMediaDeparture.orders([floating], keepsPlaying: false, pictureInPictureSupported: pictureInPictureSupported, floating: floating, floatAccepted: accepted)) : []
    return await Self.sum(others + own)
  }

  @discardableResult
  public func run(_ orders: [PageMediaDeparture.Order]) async -> Int {
    await Self.sum(start(orders))
  }

  private func start(_ orders: [PageMediaDeparture.Order]) -> [Task<Int, Never>] {
    guard hooks.stillAway() else { return [] }
    return orders.filter { hooks.knows($0.frame) }.map { order in Task { @MainActor in await self.depart(order) } }
  }

  private func depart(_ order: PageMediaDeparture.Order) async -> Int {
    guard hooks.stillAway(), hooks.knows(order.frame) else { return 0 }
    let answer: Answer = await first(otherwise: .late) { await self.submit(order) }
    guard hooks.stillAway(), hooks.knows(order.frame) else { return 0 }
    let reply: Int
    switch answer {
    case .unsent:
      return 0
    case .late:
      if latePages.insert(order.frame.pageID).inserted { hooks.late(order.frame.pageID, privacy[order.frame.pageID] ?? true) }
      return 0
    case .paused(let count):
      reply = count
    }
    let paused = min(max(reply, 0), PageMediaDeparture.mostPausedPerFrame)
    guard paused > 0 else { return 0 }
    if countedPages.insert(order.frame.pageID).inserted {
      hooks.counted(order.frame.pageID, privacy[order.frame.pageID] ?? true)
    }
    return paused
  }

  private static func sum(_ pending: [Task<Int, Never>]) async -> Int {
    var total = 0
    for task in pending {
      let (sum, overflowed) = total.addingReportingOverflow(await task.value)
      total = overflowed ? .max : sum
    }
    return total
  }

  private func submit(_ order: PageMediaDeparture.Order) async -> Answer {
    guard hooks.stillAway(), hooks.knows(order.frame) else { return .unsent }
    unconfirmed.insert(order.frame)
    var stamped = order
    stamped.leftAt = leftAt
    let paused = await hooks.depart(stamped)
    if hooks.stillAway() { unconfirmed.remove(order.frame) }
    return .paused(paused)
  }

  private func first<Reply: Sendable>(otherwise: Reply, _ work: @escaping @MainActor () async -> Reply) async -> Reply {
    let limit = answerLimit
    let timer = timer
    return await withCheckedContinuation { (continuation: CheckedContinuation<Reply, Never>) in
      let first = PageMediaFirstAnswer(continuation)
      let deadline = Task { @MainActor in
        await timer(limit)
        if !Task.isCancelled { first.give(otherwise) }
      }
      Task { @MainActor in
        let answer = await work()
        deadline.cancel()
        first.give(answer)
      }
    }
  }
}
