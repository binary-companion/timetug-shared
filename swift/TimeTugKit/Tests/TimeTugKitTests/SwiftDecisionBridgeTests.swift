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
