import AppKit

/// Takes the Finder's Send with Mac2Windows. `NSMessage` and `NSPortName` in Info.plist name this.
/// The Finder waits for the call to return, so it only hands the paths on.
final class FinderService: NSObject {
    private let onFiles: ([String]) -> Void

    init(onFiles: @escaping ([String]) -> Void) {
        self.onFiles = onFiles
    }

    @objc(sendFiles:userData:error:)
    func sendFiles(
        _ pasteboard: NSPasteboard,
        userData: String?,
        error: AutoreleasingUnsafeMutablePointer<NSString?>?
    ) {
        onFiles(SendItems.files(on: pasteboard))
    }
}
