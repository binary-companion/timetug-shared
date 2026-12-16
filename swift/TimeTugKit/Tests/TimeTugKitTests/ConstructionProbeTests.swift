import Foundation
import Testing
import TimeTugKit
final class CountingGenerator: TextGenerator {
    let calls = Locked(0)
    func availability() async -> TextGeneratorAvailability {
        calls.update { $0 += 1 }
        return .temporarilyUnavailable(reason: "probe")
    }
    func generate(instructions: String, prompt: String) async throws -> String {
        Issue.record("Unexpected generation")
        throw HostError.Denied
    }
}
@Test func legacyConstruction() async throws {
    let host = Host()
    var settings = host.settings.load()
    settings.inferenceEnabled = true
    host.settings.save(settings: settings)
    var interfaces = host.interfaces
    let generator = CountingGenerator()
    interfaces.textGenerator = generator
    let dir = temporaryDirectory("legacy")
    defer { try? FileManager.default.removeItem(at: dir) }
    var engine: Engine? = try Engine(config: host.config(directory: dir), host: interfaces, observer: host.observer)
    weak var weakEngine = engine
    await engine?.start()
    #expect(generator.calls.get() > 0)
    #expect(engine?.currentSummary().inferenceStatus == .unavailable(reason: "temporary: probe"))
    engine?.shutdown()
    engine = nil
    #expect(weakEngine == nil)
}

final class FakeTyped: TypedAdjudicator {
    func probe() -> Bool { Issue.record("inert callback should not run"); return false }
}
@Test func typedConstruction() async throws {
    let host = Host()
    var settings = host.settings.load()
    settings.inferenceEnabled = true
    host.settings.save(settings: settings)
    var interfaces = host.interfaces
    let generator = CountingGenerator()
    interfaces.textGenerator = generator
    let dir = temporaryDirectory("typed")
    defer { try? FileManager.default.removeItem(at: dir) }
    var typed: FakeTyped? = FakeTyped()
    weak var released = typed
    var engine: Engine? = try Engine.newWithTypedAdjudicator(config: host.config(directory: dir), host: interfaces, observer: host.observer, adjudicator: typed!)
    typed = nil
    #expect(released != nil)
    await engine?.start()
    #expect(engine?.currentSummary().inferenceStatus == .noEngine)
    engine?.shutdown()
    engine = nil
    #expect(released == nil)
    #expect(generator.calls.get() == 0)
}
