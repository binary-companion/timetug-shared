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
private final class LocalFake: LocalDecisionProvider {
    let seen = Locked<[LocalDecisionRequest]>([]), cancelled = Locked(0), returned = Locked(0)
    let answer: String?, suspend: Bool
    init(_ answer: String?, suspend: Bool = false) { self.answer = answer; self.suspend = suspend }
    func decide(request: LocalDecisionRequest) async -> String? {
        seen.update { $0.append(request) }
        await MainActor.run { MainActor.preconditionIsolated() }
        if suspend {
            do { try await Task.sleep(for: .seconds(90)) }
            catch { cancelled.update { $0 += 1 } }
        }
        returned.update { $0 += 1 }; return answer // deliberately hostile late same
    }
}
private func pairEngine(_ p: LocalFake, _ dir: URL, _ old: CountingGenerator,
                        enabled: Bool = true, available: Bool = true, local: Bool = true,
                        supported: [String] = []) async throws -> Engine {
    let h = Host(); var i = h.interfaces; i.http = PairHTTP(); i.textGenerator = old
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
