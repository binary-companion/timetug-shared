import Foundation
import Testing
import TimeTugKit

final class ProbeProvider: LocalDecisionProvider {
    let calls = Locked(0)
    func decide(request: LocalDecisionRequest) async -> String? {
        calls.update { $0 += 1 }; return nil
    }
}
@Test func bridgeConstruction() async throws {
    let h = Host(), dir = temporaryDirectory("bridge")
    defer { try? FileManager.default.removeItem(at: dir) }
    let old = CountingGenerator(); var i = h.interfaces; i.textGenerator = old
    final class WeakP: @unchecked Sendable {
        weak var value: ProbeProvider?
        init(_ p: ProbeProvider?) { value = p }
    }
    var p: ProbeProvider? = ProbeProvider(); let box = WeakP(p)
    var e: Engine? = try Engine.newWithLocalDecisionProvider(config: h.config(directory: dir),
        host: i, observer: h.observer, registration: LocalDecisionRegistration(
            providerId: "fixture", modelId: "synthetic", available: true, onDevice: true,
            supported: []), provider: p!)
    p = nil; #expect(box.value != nil)
    await e?.start(); #expect(box.value?.calls.get() == 0); #expect(old.calls.get() == 0)
    e?.shutdown(); e = nil
    #expect(await waitUntil("release") { box.value == nil })
}

// MARK: - Task 8a fixture: the real boundary, production system clock, fake HTTP only.

private final class PairHTTP: HttpTransport {
    let start = Date().addingTimeInterval(3600)
    func send(request: HttpRequest) async throws -> HttpResponse {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(secondsFromGMT: 0); f.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        let id = request.url.lastPathComponent
        // Same-title events inside the time gate merge by rule (`SameTitle`), so no model would be asked. The second
        // feed's title differs and sorts after "Standup", which keeps the ambiguous pair's `titleA` deterministic.
        let title = id == "2.ics" ? "Team sync" : "Standup"
        let text = feed(title: { _ in title }, notes: "EXCLUDED_CANARY")
            .replacingOccurrences(of: "uid-0@example.com", with: "\(id)@example.invalid")
            .replacingOccurrences(of: "20261114T110000Z", with: f.string(from: start))
            .replacingOccurrences(of: "20261114T113000Z", with: f.string(from: start.addingTimeInterval(1800)))
        return HttpResponse(status: 200, headers: ["content-type":"text/calendar"], body: Data(text.utf8))
    }
}
/// One-shot async gate: `wait()` suspends on a continuation (no thread, never the main actor) until `open()`; later waits
/// return at once. A waiter's cancellation does not release it, which models a provider that has queued work and only
/// notices its cancellation when control comes back.
private final class Gate: @unchecked Sendable {
    private let state = Locked<Bool>(false), waiters = Locked<[CheckedContinuation<Void, Never>]>([])
    func wait() async {
        await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
            waiters.update { $0.append(c) }
            if state.get() { release() }   // opened between the check and the append
        }
    }
    func open() { state.set(true); release() }
    private func release() { for c in waiters.update({ let all = $0; $0 = []; return all }) { c.resume() } }
}
private final class LocalFake: LocalDecisionProvider {
    let seen = Locked<[LocalDecisionRequest]>([]), cancelled = Locked(0), returned = Locked(0)
    /// Task 9c: requests that reached the provider, and answers it actually generated (after any cancellation check).
    let entered = Locked(0), generated = Locked(0), cancelSeenWhileHeld = Locked(0)
    let answer: String?, suspend: Bool
    /// `ack: false` withholds the cancellation acknowledgment (the RED fault control: the counter must then stay 0).
    /// `gate`: hold the request here before generating. `honorCancel: false` drops the post-release cancellation guard.
    /// `block`: hold the polling thread synchronously for that long (F4).
    let ack: Bool, gate: Gate?, honorCancel: Bool, block: TimeInterval
    init(_ answer: String?, suspend: Bool = false, ack: Bool = true, gate: Gate? = nil,
         honorCancel: Bool = true, block: TimeInterval = 0) {
        self.answer = answer; self.suspend = suspend; self.ack = ack; self.gate = gate
        self.honorCancel = honorCancel; self.block = block
    }
    func decide(request: LocalDecisionRequest) async -> String? {
        seen.update { $0.append(request) }
        entered.update { $0 += 1 }
        await MainActor.run { MainActor.preconditionIsolated() }
        if block > 0 { blockThread(block) }   // a synchronous body: blocks this pool thread only
        if suspend {
            do { try await Task.sleep(for: .seconds(90)) }
            catch { if ack { cancelled.update { $0 += 1 } } }
        }
        if let gate {
            await withTaskCancellationHandler { await gate.wait() } onCancel: { cancelSeenWhileHeld.update { $0 += 1 } }
            if honorCancel && Task.isCancelled { returned.update { $0 += 1 }; return nil }
            generated.update { $0 += 1 }
        }
        returned.update { $0 += 1 }; return answer // deliberately hostile late same
    }
}
private func pairEngine(_ p: LocalFake, _ dir: URL, _ old: CountingGenerator,
                        enabled: Bool = true, available: Bool = true, local: Bool = true,
                        supported: [String] = [], sink: DiagnosticSink? = nil) async throws -> Engine {
    let h = Host(); var i = h.interfaces; i.http = PairHTTP(); i.textGenerator = old
    if let sink { i.diagnostics = sink }
    var s = h.settings.load(); s.inferenceEnabled = enabled; h.settings.save(settings: s)
    let e = try Engine.newWithLocalDecisionProvider(config: h.config(directory: dir), host: i,
        observer: h.observer, registration: LocalDecisionRegistration(providerId: "fixture",
        modelId: "synthetic", available: available, onDevice: local, supported: supported), provider: p)
    await e.start()
    for n in 1...2 {
        h.authorization.link.set("https://feed\(n).example.com/\(n).ics")  // one host per account: the engine keys iCal accounts by host
        await e.send(command: .addAccount(kindId: "icalsub"))
        try #require(await waitUntil("account") { e.currentSummary().accounts.count == n })
    }
    return e
}
@Test @MainActor func bridgeRoundTrip() async throws {
    let dir = temporaryDirectory("decision"), p = LocalFake("same"), old = CountingGenerator()
    defer { try? FileManager.default.removeItem(at: dir) }
    let e = try await pairEngine(p, dir, old); defer { e.shutdown() }
    try #require(await waitUntil("decision") { p.returned.get() == 1 })
    let r = try #require(p.seen.get().first)
    #expect(r.decisionId == "timetug.same_appointment.v1")
    #expect(r.choices.map(\.id) == ["same", "different", "unsure"])
    #expect(r.choices.allSatisfy { !$0.description.isEmpty })
    #expect(!r.question.contains("Standup")); #expect(r.evidence.count == 1)
    #expect(r.remainingMillis > 0 && r.remainingMillis <= 30000)
    let data = try #require(r.evidence.first); #expect(!data.contains("EXCLUDED_CANARY"))
    let obj = try #require(try JSONSerialization.jsonObject(with: Data(data.utf8)) as? [String:Any])
    #expect(Set(obj.keys) == ["titleA","titleB","startOffsetMinutes","endOffsetMinutes","overlapMinutes"])
    #expect(obj["titleA"] as? String == "Standup")
    #expect(await waitUntil("merge") { e.currentEvents().count == 1 })
    #expect(await waitUntil("saved") { FileManager.default.fileExists(atPath: dir.appendingPathComponent("dedup-state.json").path) })
    #expect(old.calls.get() == 0); #expect(p.seen.get().count == 1)
}

// MARK: - Task 8b: negative and positive vectors, one engine each. Serialized: each case owns real timers and a real engine.

/// A synchronous sleep (`Thread.sleep` is unavailable in async code, which is the point: this blocks the calling thread).
private func blockThread(_ seconds: TimeInterval) { usleep(UInt32(seconds * 1_000_000)) }
/// Holds for `seconds` and reports whether `condition` stayed false the whole time. A bounded negative wait: a send that
/// arrives late (after the round trip that triggered the check) is caught, not missed. 0.5 s is long against the
/// millisecond latency of a send, and short enough for four modes.
private func staysFalse(_ seconds: Double = 0.5, _ condition: @Sendable () -> Bool) async -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if condition() { return false }
        try? await Task.sleep(nanoseconds: 10_000_000)
    }
    return !condition()
}
private let stateFile = "dedup-state.json"
private func persisted(_ dir: URL) -> Bool { FileManager.default.fileExists(atPath: dir.appendingPathComponent(stateFile).path) }

@Suite(.serialized) struct DecisionBridgeMatrix {
    // Only the exact ids `different` and `unsure` persist a verdict here; `same` has its own merge test above.
    @Test(arguments: ["different", "unsure", "Same", "same ", "", "unknown", "<nil>"])
    func bridgeChoices(_ answer: String) async throws {
        let dir = temporaryDirectory("choice"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake(answer == "<nil>" ? nil : answer)
        let e = try await pairEngine(p, dir, old)
        try #require(await waitUntil("answered") { p.returned.get() > 0 })
        let valid = ["different", "unsure"].contains(answer)
        if valid { #expect(await waitUntil("persisted") { persisted(dir) }) }
        await e.send(command: .refresh)
        #expect(e.currentEvents().count == 2); e.shutdown(); #expect(old.calls.get() == 0)
        let file = dir.appendingPathComponent(stateFile)
        if valid { #expect(try String(contentsOf: file, encoding: .utf8).contains("\"\(answer)\"")) }
        else { #expect(!FileManager.default.fileExists(atPath: file.path)) }
    }

    @Test(arguments: ["disabled", "unavailable", "remote", "unsupported"])
    func bridgeNoSend(_ mode: String) async throws {
        let dir = temporaryDirectory("off"), p = LocalFake("same"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let e = try await pairEngine(p, dir, old, enabled: mode != "disabled",
            available: mode != "unavailable", local: mode != "remote",
            supported: mode == "unsupported" ? ["other.example.v1"] : [])
        defer { e.shutdown() }
        // The fixture really imports two unmerged look-alikes; with no model they stay two.
        try #require(await waitUntil("both events") { e.currentEvents().count == 2 })
        await e.send(command: .refresh)
        #expect(e.currentEvents().count == 2)
        // M1: dwell, so a late send cannot slip past the emptiness check.
        #expect(await staysFalse { !p.seen.get().isEmpty || persisted(dir) }, "a request was sent although \(mode)")
        #expect(p.seen.get().isEmpty); #expect(old.calls.get() == 0)
        #expect(!persisted(dir))
        if mode == "disabled" {
            await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: true)))
            #expect(await waitUntil("enabled") { p.returned.get() == 1 && e.currentEvents().count == 1 })
            #expect(p.seen.get().count == 1)   // exactly one request after enabling
            #expect(old.calls.get() == 0)
        }
    }

    // Redaction: whatever the provider answers, no title, evidence key, notes canary or invalid-output text reaches diagnostics.
    @Test(arguments: ["same", "different", "unsure", "INVALID_OUTPUT_CANARY", "<nil>"])
    func bridgeRedaction(_ answer: String) async throws {
        let dir = temporaryDirectory("redact"), old = CountingGenerator(), sink = CollectingSink()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake(answer == "<nil>" ? nil : answer)
        let e = try await pairEngine(p, dir, old, sink: sink)
        try #require(await waitUntil("answered") { p.returned.get() > 0 })
        await e.send(command: .refresh); e.shutdown()
        #expect(old.calls.get() == 0)
        let logged = sink.lines.get().map { String(describing: $0) } + sink.events.get().map { String(describing: $0) }
        #expect(!logged.isEmpty)   // the sink is wired: connector diagnostics did arrive
        for canary in ["Standup", "Team sync", "EXCLUDED_CANARY", "INVALID_OUTPUT_CANARY", "titleA", "titleB", "OffsetMinutes", "overlapMinutes", "same_appointment"] {
            #expect(!logged.contains { $0.contains(canary) }, "\(canary) leaked into diagnostics")
        }
    }

    // MARK: Task 9a: cancellation, each way, on its own engine.

    @Test(arguments: ["disable", "shutdown", "timeout", "drop"])
    @MainActor func bridgeCancellation(_ mode: String) async throws {
        let dir = temporaryDirectory("cancel"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        var p: LocalFake? = LocalFake("same", suspend: true)
        let seen = p!.seen, cancelled = p!.cancelled, returned = p!.returned
        weak var released = p
        var e: Engine? = try await pairEngine(p!, dir, old); p = nil
        try #require(await waitUntil("started") { seen.get().count == 1 })
        #expect(e?.currentEvents().count == 2)
        let clock = ContinuousClock(), start = clock.now
        switch mode {
        case "disable": await e?.send(command: .applySettings(SettingsPatch(inferenceEnabled: false)))
        case "shutdown":
            // Shutdown from a non-main context while the main actor is held synchronously: it cannot need a main-actor hop.
            let engine = try #require(e), done = Locked(false)
            Task.detached { engine.shutdown(); done.set(true) }
            let limit = Date().addingTimeInterval(5)
            while !done.get() && Date() < limit { blockThread(0.01) }
            #expect(done.get(), "shutdown needed the (blocked) main actor")
        case "drop": e = nil
        default: break   // timeout: nothing is done; the engine's own 30 s budget expires for real
        }
        try #require(await waitUntil("cancel and hostile return", timeout: mode == "timeout" ? 40 : 5) {
            cancelled.get() == 1 && returned.get() == 1
        })
        if mode != "timeout" { #expect(start.duration(to: clock.now) < .seconds(5)) }
        if mode == "disable" || mode == "timeout" { #expect(e?.currentEvents().count == 2) }
        e?.shutdown(); e = nil
        // Release follows Rust teardown freeing the handle map; allow a loaded runner 8 s (was 2 s), exiting as soon as it is gone.
        for _ in 0..<800 where released != nil { try await Task.sleep(for: .milliseconds(10)) }
        #expect(released == nil); #expect(old.calls.get() == 0)
        #expect(!persisted(dir))
    }

    // RED fault control for the cancellation counter: with the acknowledgment withheld the counter stays 0 although the
    // engine did cancel (the hostile late `same` still comes back, and is still not applied).
    @Test @MainActor func bridgeCancellationNeedsTheAcknowledgment() async throws {
        let dir = temporaryDirectory("cancel-red"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same", suspend: true, ack: false)
        let e = try await pairEngine(p, dir, old)
        try #require(await waitUntil("started") { p.seen.get().count == 1 })
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: false)))
        #expect(await waitUntil("late return") { p.returned.get() == 1 })   // cancelled, so it woke early
        #expect(p.cancelled.get() == 0)
        #expect(e.currentEvents().count == 2); #expect(!persisted(dir))
        e.shutdown()
    }

    // MARK: Task 9b: two engines never share a provider's fate.

    // This test makes only per-engine assertions, so it is safe in the parallel suite. The process-global foreign-future
    // handle count is asserted separately in `HandleDrain` below, which only the serialized smoke run enables (I1).
    @Test func bridgeIsolation() async throws {
        let a = temporaryDirectory("a"), b = temporaryDirectory("b")
        defer { try? FileManager.default.removeItem(at: a); try? FileManager.default.removeItem(at: b) }
        let slow = LocalFake("same", suspend: true), fast = LocalFake("different")
        let oldA = CountingGenerator(), oldB = CountingGenerator()
        let x = try await pairEngine(slow, a, oldA)
        try #require(await waitUntil("slow") { slow.seen.get().count == 1 })
        let y = try await pairEngine(fast, b, oldB)
        defer { y.shutdown() }
        try #require(await waitUntil("fast") { fast.returned.get() == 1 })
        #expect(slow.returned.get() == 0); x.shutdown()
        #expect(await waitUntil("only x cancelled") { slow.cancelled.get() == 1 })
        #expect(fast.cancelled.get() == 0); #expect(y.currentEvents().count == 2)
        #expect(!persisted(a))
        #expect(await waitUntil("only y persisted") { persisted(b) })
        #expect(oldA.calls.get() == 0); #expect(oldB.calls.get() == 0)
    }

    // MARK: Task 9c: work queued before generation.

    @Test @MainActor func bridgeQueuedBeforeGeneration() async throws {
        let dir = temporaryDirectory("queued"), old = CountingGenerator(), gate = Gate()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same", gate: gate)
        let e = try await pairEngine(p, dir, old); defer { e.shutdown() }
        try #require(await waitUntil("entered") { p.entered.get() == 1 })
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: false)))
        try #require(await waitUntil("told to cancel") { p.cancelSeenWhileHeld.get() == 1 })
        gate.open()   // control returns to the cancelled provider
        try #require(await waitUntil("provider finished") { p.returned.get() == 1 })
        #expect(p.generated.get() == 0); #expect(e.currentEvents().count == 2); #expect(!persisted(dir))
        // A fresh enabled request (the gate stays open) generates exactly once and merges.
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: true)))
        #expect(await waitUntil("fresh request") { p.generated.get() == 1 && e.currentEvents().count == 1 })
        #expect(await waitUntil("saved") { persisted(dir) })
        #expect(p.entered.get() == 2); #expect(p.generated.get() == 1); #expect(old.calls.get() == 0)
    }

    // RED control: without the post-release guard the provider does generate after cancellation, so the counter
    // above really observes it; the engine still discards that late answer.
    @Test @MainActor func bridgeQueuedWorkWithoutTheGuardGeneratesButIsDiscarded() async throws {
        let dir = temporaryDirectory("queued-red"), old = CountingGenerator(), gate = Gate()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same", gate: gate, honorCancel: false)
        let e = try await pairEngine(p, dir, old); defer { e.shutdown() }
        try #require(await waitUntil("entered") { p.entered.get() == 1 })
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: false)))
        try #require(await waitUntil("told to cancel") { p.cancelSeenWhileHeld.get() == 1 })
        gate.open()
        try #require(await waitUntil("provider finished") { p.returned.get() == 1 })
        #expect(p.generated.get() == 1)                         // the control: the unguarded provider generates
        #expect(e.currentEvents().count == 2); #expect(!persisted(dir))   // and the engine still drops it
        #expect(old.calls.get() == 0)
    }

    // MARK: F4: a host that blocks or never returns cannot stall or corrupt the engine.

    // A synchronous blocking body occupies one Swift pool thread, not the engine: refresh and settings stay responsive,
    // and the late `same` that follows disabling is not applied. Margins (M2): the body blocks 6 s and the two round trips
    // must finish in under 3 s, so a healthy engine (tens of ms) has ~3 s of headroom against a load spike and a stalled
    // one (~6 s) is still caught with ~3 s to spare. The cooperative pool has at least as many threads as cores (a CI
    // runner has 3+), and only one is blocked here; a one-thread pool would fail this test for a reason unrelated to the engine.
    @Test @MainActor func bridgeBlockingProviderDoesNotStallTheEngine() async throws {
        let dir = temporaryDirectory("blocking"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same", block: 6)
        let e = try await pairEngine(p, dir, old); defer { e.shutdown() }
        try #require(await waitUntil("entered") { p.entered.get() == 1 })
        let clock = ContinuousClock(), start = clock.now
        await e.send(command: .refresh)
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: false)))
        #expect(start.duration(to: clock.now) < .seconds(3), "the engine waited for the blocked provider")
        #expect(e.currentEvents().count == 2)
        try #require(await waitUntil("blocked body ends", timeout: 20) { p.returned.get() == 1 })
        await e.send(command: .refresh)
        #expect(e.currentEvents().count == 2); #expect(!persisted(dir)); #expect(old.calls.get() == 0)
    }

    // A provider that never returns and never looks at cancellation: shutdown while it is suspended neither deadlocks
    // nor persists a verdict. (Whether dropping the engine releases the provider is asserted in `bridgeConstruction` and
    // `bridgeCancellation`, which hold a weak reference; this test does not.) The gate is opened only for cleanup.
    @Test @MainActor func bridgeNeverReturningProviderIsShutDownWithoutWaiting() async throws {
        let dir = temporaryDirectory("never"), old = CountingGenerator(), gate = Gate()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same", gate: gate)
        let e = try await pairEngine(p, dir, old)
        try #require(await waitUntil("entered") { p.entered.get() == 1 })
        let clock = ContinuousClock(), start = clock.now
        let done = Locked(false)
        Task.detached { e.shutdown(); done.set(true) }
        #expect(await waitUntil("shutdown returns", timeout: 5) { done.get() })
        #expect(start.duration(to: clock.now) < .seconds(5))
        #expect(p.returned.get() == 0)   // it is still suspended: the engine did not wait for it
        gate.open()                       // cleanup, and a late answer after shutdown
        try #require(await waitUntil("late return", timeout: 5) { p.returned.get() == 1 })
        #expect(!persisted(dir)); #expect(e.currentEvents().count == 2); #expect(old.calls.get() == 0)
    }
}

// MARK: I1: the process-global handle count, in its own serialized single-test run.

/// `uniffiForeignFutureHandleCount…` counts every outstanding foreign future of the whole process, so equality with an
/// earlier reading is meaningful only when no other test runs. CI's main suite runs in parallel, so this test is enabled
/// only by `scripts/ci/swift-decision-smoke.sh` (`TT_SERIAL_GLOBAL_ASSERTIONS=1`, `--no-parallel`), which also fails if
/// the test did not run. Release builds only: the counter is compiled out of debug builds.
#if !DEBUG
@Suite(.serialized) struct HandleDrain {
    @Test(.enabled(if: ProcessInfo.processInfo.environment["TT_SERIAL_GLOBAL_ASSERTIONS"] == "1",
                   "needs a process to itself: run scripts/ci/swift-decision-smoke.sh"))
    func bridgeHandlesDrain() async throws {
        let a = temporaryDirectory("drain-a"), b = temporaryDirectory("drain-b")
        defer { try? FileManager.default.removeItem(at: a); try? FileManager.default.removeItem(at: b) }
        let before = uniffiForeignFutureHandleCountTimetugEngineFfi()
        let slow = LocalFake("same", suspend: true), fast = LocalFake("different")
        let x = try await pairEngine(slow, a, CountingGenerator())
        try #require(await waitUntil("slow") { slow.seen.get().count == 1 })
        let y = try await pairEngine(fast, b, CountingGenerator())
        try #require(await waitUntil("fast") { fast.returned.get() == 1 })
        x.shutdown(); y.shutdown()
        #expect(await waitUntil("handles drained") { uniffiForeignFutureHandleCountTimetugEngineFfi() == before })
    }
}
#endif

// MARK: Runtime provider lifecycle (TimeTug #263): the same real boundary, providers added while the engine runs.

private func runtimeRegistration(_ id: String, revision: UInt32 = 0, available: Bool = true) -> RuntimeProviderRegistration {
    RuntimeProviderRegistration(providerId: id, revision: revision, onDevice: true,
        models: [RuntimeModelRegistration(modelId: "m1", available: available, supported: [])])
}
private func runtimeEngine(_ dir: URL, _ old: CountingGenerator, enabled: Bool = true) async throws -> Engine {
    let h = Host(); var i = h.interfaces; i.http = PairHTTP(); i.textGenerator = old
    var s = h.settings.load(); s.inferenceEnabled = enabled; h.settings.save(settings: s)
    let e = try Engine.newWithRuntimeProviders(config: h.config(directory: dir), host: i, observer: h.observer)
    await e.start()
    for n in 1...2 {
        h.authorization.link.set("https://feed\(n).example.com/\(n).ics")
        await e.send(command: .addAccount(kindId: "icalsub"))
        try #require(await waitUntil("account") { e.currentSummary().accounts.count == n })
    }
    return e
}

@Suite(.serialized) struct RuntimeProviderBridge {
    // Registered but unavailable at launch, selected, then available: the same engine judges, with no reconstruction.
    @Test @MainActor func runtimeProviderRoundTrip() async throws {
        let dir = temporaryDirectory("runtime"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same")
        let e = try await runtimeEngine(dir, old); defer { e.shutdown() }
        try #require(await waitUntil("both events") { e.currentEvents().count == 2 })
        try e.registerRuntimeProvider(provider: runtimeRegistration("p1", available: false), callback: p)
        try e.selectRuntimeModel(providerId: "p1", modelId: "m1")
        #expect(await staysFalse { !p.seen.get().isEmpty }, "a request was sent while the model was unavailable")
        #expect(e.currentEvents().count == 2)
        try e.updateRuntimeModelAvailability(providerId: "p1", modelId: "m1", available: true)
        #expect(await waitUntil("decision") { p.returned.get() == 1 })
        let r = try #require(p.seen.get().first)
        #expect(r.decisionId == "timetug.same_appointment.v1"); #expect(r.evidence.count == 1)
        #expect(await waitUntil("merge") { e.currentEvents().count == 1 })
        #expect(old.calls.get() == 0)
        let snapshot = try e.runtimeProviderSnapshot()
        #expect(snapshot.selection == RuntimeSelection(providerId: "p1", modelId: "m1"))
    }

    // No send before opt-in, however it is registered, available and selected; consent alone then releases it.
    @Test @MainActor func runtimeProviderNoSendBeforeOptIn() async throws {
        let dir = temporaryDirectory("runtime-off"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let p = LocalFake("same")
        let e = try await runtimeEngine(dir, old, enabled: false); defer { e.shutdown() }
        try e.registerRuntimeProvider(provider: runtimeRegistration("p1"), callback: p)
        try e.selectRuntimeModel(providerId: "p1", modelId: "m1")
        #expect(await staysFalse { !p.seen.get().isEmpty || persisted(dir) })
        #expect(e.currentEvents().count == 2)
        await e.send(command: .applySettings(SettingsPatch(inferenceEnabled: true)))
        #expect(await waitUntil("enabled") { p.returned.get() == 1 && e.currentEvents().count == 1 })
        #expect(old.calls.get() == 0)
    }

    // A provider removed while a request is suspended is told to cancel; its hostile late `same` is never applied;
    // a second provider added at run time then answers on the same engine.
    @Test @MainActor func runtimeProviderRemovalCancelsAndDiscardsLateAnswers() async throws {
        let dir = temporaryDirectory("runtime-remove"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let slow = LocalFake("same", suspend: true), fast = LocalFake("different")
        let e = try await runtimeEngine(dir, old); defer { e.shutdown() }
        try e.registerRuntimeProvider(provider: runtimeRegistration("slow"), callback: slow)
        try e.selectRuntimeModel(providerId: "slow", modelId: "m1")
        try #require(await waitUntil("started") { slow.seen.get().count == 1 })
        try e.registerRuntimeProvider(provider: runtimeRegistration("fast"), callback: fast)
        #expect(slow.cancelled.get() == 0, "adding another provider must not cancel the selected one's work")
        _ = try e.removeRuntimeProvider(providerId: "slow")
        #expect(await waitUntil("cancel and hostile return") { slow.cancelled.get() == 1 && slow.returned.get() == 1 })
        #expect(e.currentEvents().count == 2); #expect(!persisted(dir))
        try e.selectRuntimeModel(providerId: "fast", modelId: "m1")
        #expect(await waitUntil("fast answered") { fast.returned.get() == 1 })
        #expect(await waitUntil("persisted") { persisted(dir) })
        #expect(e.currentEvents().count == 2); #expect(old.calls.get() == 0)
    }

    @Test func runtimeProviderErrorsAreThrown() async throws {
        let dir = temporaryDirectory("runtime-errors"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let e = try await runtimeEngine(dir, old, enabled: false); defer { e.shutdown() }
        let p = LocalFake("same")
        try e.registerRuntimeProvider(provider: runtimeRegistration("p1"), callback: p)
        #expect(throws: RuntimeProviderError.Duplicate) { try e.registerRuntimeProvider(provider: runtimeRegistration("p1"), callback: p) }
        #expect(throws: RuntimeProviderError.StaleRevision) { try e.replaceRuntimeProvider(provider: runtimeRegistration("p1"), callback: p) }
        #expect(throws: RuntimeProviderError.UnknownModel) { try e.selectRuntimeModel(providerId: "p1", modelId: "zz") }
        #expect(p.seen.get().isEmpty)
    }

    // The durable outcome crosses the boundary: a healthy removal and replacement are `.durable`, a flush agrees, and a
    // stopped engine refuses both with `.Stopped` and changes nothing.
    @Test func runtimeProviderRemovalReportsDurability() async throws {
        let dir = temporaryDirectory("runtime-durable"), old = CountingGenerator()
        defer { try? FileManager.default.removeItem(at: dir) }
        let e = try await runtimeEngine(dir, old, enabled: false); defer { e.shutdown() }
        let p = LocalFake("same")
        try e.registerRuntimeProvider(provider: runtimeRegistration("p1"), callback: p)
        #expect(try e.replaceRuntimeProvider(provider: runtimeRegistration("p1", revision: 1), callback: p) == .durable)
        #expect(try e.removeRuntimeProvider(providerId: "p1") == .durable)
        #expect(try e.flushRuntimeProviderPurge() == .durable)
        try e.registerRuntimeProvider(provider: runtimeRegistration("p2"), callback: p)
        e.shutdown()
        #expect(throws: RuntimeProviderError.Stopped) { try e.removeRuntimeProvider(providerId: "p2") }
        #expect(throws: RuntimeProviderError.Stopped) { try e.replaceRuntimeProvider(provider: runtimeRegistration("p2", revision: 1), callback: p) }
        #expect(try e.runtimeProviderSnapshot().providers.count == 1)
    }
}
