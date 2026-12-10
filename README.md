# timetug-shared

**This branch is the retired Swift implementation (1.x). The library is Rust on `main` from 2.0.0.**

Nothing here is developed or released on a merge any more; the branch is kept read-only as history, and the published tags and packages are permanent.

This branch holds the platform-neutral logic of [TimeTug](https://github.com/binary-companion/timetug) written in Swift: `TimeTugCore` (the calendar store, duplicate resolution, takeover scheduling, agenda and widget snapshot) and `CalendarBridge` (the adapter between the connector library and Core), on top of [calendar-connectors](https://github.com/binary-companion/calendar-connectors). It builds and is tested on macOS, Linux, Windows x64 and Windows ARM64. For the current library see `main`.

## Use

```swift
.package(url: "https://github.com/binary-companion/timetug-shared", from: "1.0.0")
```

Products: `TimeTugCore`, `CalendarBridge`. Core never reads the clock: callers pass `now: Date`.

## Releases

Nothing is released from this branch on a merge or a push. For an emergency 1.x fix, dispatch the `Release` workflow on `1.x` and type the confirmation `release 1.x`; only that exact string publishes a version tag (`X.Y.Z`) and a GitHub release. The `semver:major`, `semver:minor` or `semver:patch` labels of the merged pull requests since the latest tag choose the bump (patch is the default), and the release notes record the `calendar-connectors` version the code was built and tested with. A confirmed release notifies nobody: dependent bumps are now made by hand. Published tags are immutable; the history and the last Swift release stay available. `main` is the current line from 2.0.0.

## License

MIT with the Commons Clause (no selling the software). See [LICENSE](LICENSE).
