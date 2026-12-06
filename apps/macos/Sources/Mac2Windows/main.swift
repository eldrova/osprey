import AppKit

switch Launch.parse(Array(CommandLine.arguments.dropFirst())) {
case .failure(let error):
    FileHandle.standardError.write(Data("\(error.message)\n\(Launch.usage)\n".utf8))
    exit(64)

case .success(.render(let request)):
    // This path never touches NSApplication, so it has no window, Dock tile or status item.
    do {
        try PanelRenderer.write(request)
    } catch {
        FileHandle.standardError.write(Data("render failed: \(error)\n".utf8))
        exit(1)
    }

case .success(.app(let options)):
    run(.run(options))

case .success(.selfTest):
    run(.selfTest)
}

@MainActor
private func run(_ mode: AppMode) {
    let delegate = AppDelegate(mode: mode)
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.delegate = delegate
    // NSApplication holds its delegate weakly.
    withExtendedLifetime(delegate) {
        app.run()
    }
}
