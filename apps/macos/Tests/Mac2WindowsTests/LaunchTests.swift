import Testing

@testable import Mac2Windows

@Suite struct LaunchTests {
    @Test func `no arguments start the app`() {
        #expect(Launch.parse([]) == .success(.app(AppOptions())))
    }

    @Test func `system arguments are ignored`() {
        #expect(Launch.parse(["-AppleLanguages", "(tr)"]) == .success(.app(AppOptions())))
    }

    @Test func `a data folder starts a second instance`() {
        #expect(
            Launch.parse(["--data-dir", "/tmp/a"]) == .success(.app(AppOptions(dataDir: "/tmp/a"))))
    }

    @Test func `a probe parses`() {
        #expect(
            Launch.parse(["--data-dir", "/tmp/a", "--discovery-probe", "8"])
                == .success(.app(AppOptions(dataDir: "/tmp/a", probeSeconds: 8))))
    }

    @Test func `a send probe needs a discovery probe`() {
        guard case .failure = Launch.parse(["--data-dir", "/tmp/a", "--send-probe", "/tmp/f"]) else {
            Issue.record("parsed")
            return
        }
    }

    // A release build has none of the acting probes, so there each of these is an unknown option.
    #if DEBUG
    @Test func `a send probe parses`() {
        #expect(
            Launch.parse(["--data-dir", "/tmp/a", "--discovery-probe", "8", "--send-probe", "/tmp/f"])
                == .success(.app(AppOptions(dataDir: "/tmp/a", probeSeconds: 8, sendPath: "/tmp/f"))))
    }

    @Test func `the usage names the acting probes`() {
        for option in ["--send-probe", "--accept-probe", "--show-code-probe", "--enter-code-probe",
            "--auto-accept-probe"]
        {
            #expect(Launch.usage.contains(option))
        }
    }

    @Test func `accepting needs a probe`() {
        #expect(
            Launch.parse(["--data-dir", "/tmp/a", "--discovery-probe", "8", "--accept-probe"])
                == .success(.app(AppOptions(dataDir: "/tmp/a", probeSeconds: 8, acceptsAsks: true))))
        guard case .failure = Launch.parse(["--accept-probe"]) else {
            Issue.record("parsed")
            return
        }
    }

    @Test func `a probe accepts nothing unless told to`() {
        guard case .success(.app(let app)) = Launch.parse(["--data-dir", "/a", "--discovery-probe", "8"])
        else {
            Issue.record("did not parse")
            return
        }
        #expect(!app.acceptsAsks)
    }
    #endif

    @Test func `an idle probe parses`() {
        let parsed = Launch.parse(["--data-dir", "/tmp/a", "--idle-probe", "85"])
        #expect(parsed == .success(.app(AppOptions(dataDir: "/tmp/a", idleSeconds: 85))))
        guard case .success(.app(let options)) = parsed else { return }
        #expect(options.isProbe)
        #expect(!AppOptions(dataDir: "/tmp/a").isProbe)
    }

    @Test func `the self test stands alone`() {
        #expect(Launch.parse(["--self-test"]) == .success(.selfTest))
    }

    @Test func `a full render request parses`() {
        let parsed = Launch.parse([
            "--render-state", "idle", "--appearance", "dark", "--out", "/tmp/a.png",
        ])
        #expect(
            parsed == .success(
                .render(RenderRequest(state: .idle, appearance: .dark, out: "/tmp/a.png"))))
    }

    @Test(arguments: RenderState.allCases)
    func `every render state parses by name`(state: RenderState) {
        let parsed = Launch.parse([
            "--render-state", state.rawValue, "--appearance", "light", "--out", "a.png",
        ])
        #expect(
            parsed == .success(.render(RenderRequest(state: state, appearance: .light, out: "a.png"))))
    }

    @Test(arguments: [
        ["--render-state", "nope", "--appearance", "dark", "--out", "a.png"],
        ["--render-state", "idle", "--appearance", "blue", "--out", "a.png"],
        ["--render-state", "idle", "--appearance", "dark"],
        ["--render-state", "idle", "--out", "a.png"],
        ["--appearance", "dark", "--out", "a.png"],
        ["--render-state", "--appearance", "dark", "--out", "a.png"],
        ["--out"],
        ["--unknown"],
        ["--self-test", "--render-state", "idle", "--appearance", "dark", "--out", "a.png"],
        ["--self-test", "--data-dir", "/tmp/a"],
        ["--data-dir"],
        ["--data-dir", ""],
        ["--discovery-probe", "8"],
        ["--data-dir", "/tmp/a", "--discovery-probe", "0"],
        ["--data-dir", "/tmp/a", "--discovery-probe", "61"],
        ["--data-dir", "/tmp/a", "--discovery-probe", "soon"],
        ["--idle-probe", "85"],
        ["--data-dir", "/tmp/a", "--idle-probe", "0"],
        ["--data-dir", "/tmp/a", "--idle-probe", "301"],
        ["--data-dir", "/tmp/a", "--idle-probe", "later"],
        ["--data-dir", "/tmp/a", "--idle-probe", "85", "--discovery-probe", "8"],
        ["--data-dir", "/tmp/a", "--idle-probe", "85", "--accept-probe"],
        ["--data-dir", "/tmp/a", "--render-state", "idle", "--appearance", "dark", "--out", "a"],
    ])
    func `bad arguments are refused`(arguments: [String]) {
        guard case .failure = Launch.parse(arguments) else {
            Issue.record("accepted \(arguments)")
            return
        }
    }

    @Test func `pairing probes need a probe`() {
        for arguments in [
            ["--show-code-probe", "/tmp/c"],
            ["--enter-code-probe", "/tmp/c"],
            ["--auto-accept-probe"],
            ["--data-dir", "/d", "--discovery-probe", "9", "--auto-accept-probe"],
        ] {
            guard case .failure = Launch.parse(arguments) else {
                Issue.record("\(arguments) must fail")
                return
            }
        }
    }

    #if DEBUG
    @Test func `a pairing probe keeps its options`() {
        let result = Launch.parse([
            "--data-dir", "/d", "--discovery-probe", "9", "--show-code-probe", "/tmp/c",
            "--auto-accept-probe",
        ])
        guard case .success(.app(let options)) = result else {
            Issue.record("must parse")
            return
        }
        #expect(options.showCodeFile == "/tmp/c")
        #expect(options.autoAcceptsPaired)
        #expect(options.enterCodeFile == nil)
    }
    #endif
}
