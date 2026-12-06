import AppKit
import Foundation
import Testing

@testable import Mac2Windows

/// Reads the source Info.plist, because a test binary has none of its own.
@Suite struct FinderServiceEntryTests {
    private static let resources = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appendingPathComponent("Resources")

    private func plist() throws -> [String: Any] {
        let data = try Data(contentsOf: Self.resources.appendingPathComponent("Info.plist"))
        let root = try PropertyListSerialization.propertyList(from: data, format: nil)
        return try #require(root as? [String: Any])
    }

    private func entry() throws -> [String: Any] {
        let entries = try #require(try plist()["NSServices"] as? [[String: Any]])
        #expect(entries.count == 1)
        return try #require(entries.first)
    }

    @Test func `the entry shows in the Finder for anything a person selects`() throws {
        let entry = try entry()
        #expect(entry["NSSendFileTypes"] as? [String] == ["public.item"])
        let context = try #require(entry["NSRequiredContext"] as? [String: Any])
        #expect(context["NSApplicationIdentifier"] as? String == "com.apple.finder")
    }

    @Test func `the entry reaches this app and this method`() throws {
        let entry = try entry()
        #expect(entry["NSPortName"] as? String == (try plist()["CFBundleExecutable"] as? String))
        let message = try #require(entry["NSMessage"] as? String)
        let service = FinderService { _ in }
        #expect(service.responds(to: Selector(message + ":userData:error:")))
    }

    @Test func `the title has its text in each language`() throws {
        let entry = try entry()
        let menu = try #require(entry["NSMenuItem"] as? [String: String])
        let title = try #require(menu["default"])
        for (language, text) in [("en", "Send with Osprey"), ("tr", "Osprey ile Gönder")] {
            let url = Self.resources.appendingPathComponent("\(language).lproj/ServicesMenu.strings")
            let table = try #require(NSDictionary(contentsOf: url) as? [String: String])
            #expect(table == [title: text])
        }
    }

    @Test func `no app extension is declared`() throws {
        let plist = try plist()
        #expect(plist["NSExtension"] == nil)
        #expect(plist["EXAppExtensionAttributes"] == nil)
    }
}

@Suite(.serialized) struct FinderServiceTests {
    @Test func `every selected file and folder reaches the send`() throws {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("com.eldrova.mac2windows.test.service"))
        defer { pasteboard.releaseGlobally() }
        pasteboard.clearContents()
        let paths = ["/bin/ls", "/tmp/m2w-no-such-file", "/usr/share"]
        pasteboard.writeObjects(paths.map { URL(fileURLWithPath: $0) as NSURL })
        var received: [[String]] = []
        let service = FinderService { received.append($0) }
        service.sendFiles(pasteboard, userData: nil, error: nil)
        #expect(received == [paths])
    }
}

@Suite struct OpenAtLoginViewTests {
    /// The login footer, among the control switches, which are footers too.
    private func footer(_ view: SettingsView) -> PanelFooter? {
        view.subviews.compactMap { $0 as? PanelFooter }
            .first { $0.accessibilityLabel() == UIString.settingsOpenAtLogin.text }
    }

    private func toggle(_ view: SettingsView) -> PanelSwitch? {
        footer(view)?.subviews.compactMap { $0 as? PanelSwitch }.first
    }

    @Test func `a run with no login item has no switch and no extra height`() {
        var model = SettingsModel.sample
        let with = SettingsView(model: model)
        model.openAtLogin = nil
        let without = SettingsView(model: model)
        #expect(footer(without) == nil)
        #expect(with.frame.height == without.frame.height + PanelFooter.height)
    }

    @Test func `a line under the switch takes its own height`() {
        var model = SettingsModel.sample
        let plain = SettingsView(model: model).frame.height
        model.loginNotice = UIString.settingsLoginFailed.text
        // The view's height is rounded up, so allow under a point.
        let added = SettingsView(model: model).frame.height - plain
        #expect(abs(added - (Metrics.subLine + Metrics.padding - Metrics.footPadding)) < 1)
    }

    @Test(arguments: [(LoginStart.off, 0), (.on, 1), (.needsApproval, 1)])
    func `the switch reads the system's state`(state: LoginStart, value: Int) {
        var model = SettingsModel.sample
        model.openAtLogin = state
        #expect(toggle(SettingsView(model: model))?.accessibilityValue() as? Int == value)
    }

    @Test func `the switch is named, and a press reaches the action`() {
        var presses = 0
        var actions = PanelActions.inert
        actions.toggleOpenAtLogin = { presses += 1 }
        let control = toggle(SettingsView(model: .sample, actions: actions))
        #expect(control?.accessibilityLabel() == UIString.settingsOpenAtLogin.text)
        control?.onPress?()
        #expect(presses == 1)
    }
}

@Suite struct ControlSwitchTests {
    private func controls(_ view: SettingsView) -> [PanelSwitch] {
        view.subviews.compactMap { $0 as? PanelFooter }
            .filter { $0.accessibilityLabel() != UIString.settingsOpenAtLogin.text }
            .compactMap { $0.subviews.compactMap { $0 as? PanelSwitch }.first }
    }

    @Test func `each PC gets a switch that reads and flips its own setting`() {
        var pressed: [(String, Bool)] = []
        var actions = PanelActions.inert
        actions.setAllowControl = { pressed.append(($0, $1)) }
        let model = SettingsModel.sample
        let switches = controls(SettingsView(model: model, actions: actions))
        let pcs = model.devices.filter { $0.os == "windows" }
        #expect(switches.count == pcs.count)
        #expect(switches.map { $0.accessibilityValue() as? Int } == pcs.map { $0.allowControl ? 1 : 0 })
        switches.last?.onPress?()
        #expect(pressed.count == 1)
        #expect(pressed.first?.0 == pcs.last?.deviceID && pressed.first?.1 == true)
    }

    @Test func `a Mac gets no switch`() {
        var model = SettingsModel.sample
        model.devices = model.devices.filter { $0.os == "macos" }
        #expect(controls(SettingsView(model: model)).isEmpty)
    }

    @Test func `the Accessibility line takes its own height`() {
        var model = SettingsModel.sample
        let plain = SettingsView(model: model).frame.height
        model.accessNotice = UIString.settingsControlNeedsAccess.text
        let added = SettingsView(model: model).frame.height - plain
        #expect(abs(added - (Metrics.subLine - Metrics.footPadding)) < 1)
    }
}
