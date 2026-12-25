import AppKit

/// Draws a panel view straight into a bitmap, with no window. NSVisualEffectView has nothing
/// behind it here, so the material is approximated: the sketch's panel colour over its wall.
enum PanelRenderer {
    static let scale = 2

    enum Failure: Error {
        case bitmap
        case png
    }

    static func write(_ request: RenderRequest) throws {
        let data = try png(request)
        try data.write(to: URL(fileURLWithPath: request.out), options: .atomic)
    }

    static func png(_ request: RenderRequest) throws -> Data {
        let appearance = NSAppearance(named: request.appearance == .dark ? .darkAqua : .aqua)!
        var image: CGImage?
        appearance.performAsCurrentDrawingAppearance {
            let content = view(for: request.state)
            content.appearance = appearance
            image = bitmap(of: content)
        }
        guard let image else { throw Failure.bitmap }
        guard
            let data = NSBitmapImageRep(cgImage: image).representation(
                using: .png, properties: [:])
        else { throw Failure.png }
        return data
    }

    private static func view(for state: RenderState) -> NSView {
        switch state {
        case .idle: return IdleView(model: .sample)
        case .empty: return IdleView(model: .empty)
        case .crowded: return IdleView(model: .crowded)
        case .solid: return IdleView(model: .sample, solid: true)
        case .pick: return IdleView(model: .pick)
        case .hot: return IdleView(model: .sample, hot: true)
        case .pairCode: return PairView(model: PairModel(phase: .code("481206")))
        case .pairNearby:
            return PairView(
                model: PairModel(
                    phase: .code("481206"),
                    nearby: [
                        Device(id: "1", name: "MASAÜSTÜ-PC", kind: .desktop, status: .visible),
                        Device(id: "2", name: "\u{202E}gpj.exe", kind: .laptop, status: .visible),
                    ]))
        case .pairEntry:
            return PairView(
                model: PairModel(phase: .entry(peer: PairModel.samplePeer, notice: nil)))
        case .pairEntryPartial:
            return PairView(
                model: PairModel(phase: .entry(peer: PairModel.samplePeer, notice: nil)),
                typed: "481")
        case .pairEntryFailed:
            return PairView(
                model: PairModel(
                    phase: .entry(
                        peer: PairModel.samplePeer, notice: UIString.pairFailedInvalidCode.text)))
        case .pairWorking:
            return PairView(
                model: PairModel(phase: .pairing(peer: PairModel.samplePeer, code: "481206")))
        case .pairDone:
            return PairView(model: PairModel(phase: .paired(peer: PairModel.samplePeer)))
        case .pairFailed:
            return PairView(
                model: PairModel(phase: .failed(reason: UIString.pairFailedCodeExpired.text)))
        case .settings: return SettingsView(model: .sample)
        case .settingsEmpty:
            return SettingsView(
                model: SettingsModel(
                    devices: [], folder: UIString.doneDownloads.text, openAtLogin: .off))
        case .settingsFailed:
            var model = SettingsModel.sample
            model.notice = UIString.settingsChangeFailed.text
            return SettingsView(model: model)
        case .settingsLogin:
            var model = SettingsModel.sample
            model.openAtLogin = .needsApproval
            model.loginNotice = UIString.settingsLoginNeedsApproval.text
            // Every notice at once, the tallest footer.
            model.accessNotice = UIString.settingsControlNeedsAccess.text
            return SettingsView(model: model)
        case .settingsRename:
            var model = SettingsModel.sample
            model.renaming = model.devices.first?.deviceID
            return SettingsView(model: model)
        case .preparing: return TransferView(model: .sample(.preparing))
        case .converting: return TransferView(model: .sample(.converting(done: 1, total: 3)))
        case .waiting: return TransferView(model: .sample(.waiting))
        case .transfer: return TransferView(model: .sample(.moving(.sample)))
        case .sent:
            return TransferView(model: .sample(.sent(summary: ItemKind.summary([.photo, .photo, .photo]))))
        case .declined:
            return TransferView(
                model: .sample(
                    .stopped(
                        message: UIString.endedDeclined(peer: SendModel.samplePeer.name.text),
                        summary: ItemKind.summary([.photo, .photo, .photo]))))
        case .failed:
            return TransferView(
                model: .sample(.failed(reason: UIString.failedConnection.text, canRetry: true)))
        case .failedLong:
            return TransferView(
                model: .sample(.failed(reason: UIString.failedNotAllowed.text, canRetry: false)))
        case .ring: return RingSample()
        case .incoming: return IncomingView(model: .sample)
        case .incomingShortText: return IncomingView(model: .sampleShortText)
        case .incomingText: return IncomingView(model: .sampleText)
        case .incomingLink: return IncomingView(model: .sampleLink)
        case .incomingUnpaired: return IncomingView(model: .sampleUnpaired)
        case .receiving:
            return TransferView(
                model: .sample(.receiving(summary: IncomingModel.sample.summary, meter: .sample)))
        case .done:
            return TransferView(
                model: .sample(
                    .received(
                        summary: IncomingModel.sample.summary,
                        folder: UIString.doneDownloads.text)))
        case .doneText:
            return TransferView(
                model: .sample(
                    .received(
                        summary: IncomingModel.sampleText.summary, folder: nil, copied: true)))
        case .doneLink:
            return TransferView(
                model: .sample(
                    .received(
                        summary: IncomingModel.sampleLink.summary,
                        folder: nil,
                        link: ReceivedLink.sample.shown)))
        case .doneMixed:
            return TransferView(
                model: .sample(
                    .received(
                        summary: ItemKind.summary([.photo, .text, .link]),
                        folder: UIString.doneDownloads.text,
                        copied: true,
                        link: ReceivedLink.sample.shown)))
        case .receiveFailed:
            return TransferView(
                model: .sample(
                    .failed(
                        reason: ReceiveFlow.reasonText("insufficient_storage", ask: .sample),
                        canRetry: false)))
        case .receiveCancelled:
            return TransferView(
                model: .sample(
                    .stopped(
                        message: UIString.endedCancelled.text,
                        summary: IncomingModel.sample.summary)))
        }
    }

    static func bitmap(of view: NSView) -> CGImage? {
        let size = view.bounds.size
        guard
            let space = CGColorSpace(name: CGColorSpace.sRGB),
            let context = CGContext(
                data: nil,
                width: Int(size.width) * scale,
                height: Int(size.height) * scale,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: space,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
        // A panel's text sits on a transparent layer, where the system does not thicken it.
        context.setAllowsFontSmoothing(false)

        let graphics = NSGraphicsContext(cgContext: context, flipped: false)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = graphics
        let bounds = NSRect(origin: .zero, size: size)
        Palette.renderWall.setFill()
        bounds.fill()
        Palette.renderPanel.setFill()
        NSBezierPath(
            roundedRect: bounds, xRadius: Metrics.panelRadius, yRadius: Metrics.panelRadius
        ).fill()
        NSGraphicsContext.restoreGraphicsState()

        view.displayIgnoringOpacity(bounds, in: graphics)
        return context.makeImage()
    }
}
