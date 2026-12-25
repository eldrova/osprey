import COsprey
import Foundation

/// `config_json` of `osprey_start`.
struct CoreConfig: Encodable, Equatable {
    let name: String
    let model: String
    let dataDir: String
    let destination: String
    /// True when this device can read HEIF, which a peer finds in `DiscoverResponse.media`.
    let heif: Bool
    /// This app puts a received picture on the clipboard, so peers may send one.
    var image = true

    enum CodingKeys: String, CodingKey {
        case name, model, destination, heif, image
        case dataDir = "data_dir"
    }
}

/// `request_json` of `osprey_look_up`.
struct LookUpRequest: Encodable, Equatable {
    let host: String
    let port: UInt16
    let advertisedID: String

    enum CodingKeys: String, CodingKey {
        case host, port
        case advertisedID = "advertised_id"
    }
}

/// A `looked_up` event. `name` and `model` are peer text.
struct DeviceInfo: Decodable, Equatable {
    let deviceID: String
    let name: String
    let model: String
    let os: String
    let trust: String
    let heif: Bool
    let accepting: Bool

    enum CodingKeys: String, CodingKey {
        case name, model, os, trust, heif, accepting
        case deviceID = "device_id"
    }
}

/// `request_json` of `osprey_pair`.
struct PairRequest: Encodable, Equatable {
    let host: String
    let port: UInt16
    let code: String
    /// The id a look-up proved, so a code only ever pins the device a person chose.
    let deviceID: String

    enum CodingKeys: String, CodingKey {
        case host, port, code
        case deviceID = "device_id"
    }
}

/// One device of `osprey_list_peers`, or a `paired` event. `name` is peer text.
struct PairedDevice: Decodable, Equatable {
    let deviceID: String
    let name: String
    let os: String
    let autoAccept: Bool
    /// This device may use this Mac's keyboard and mouse. A `paired` event leaves it out.
    var allowControl = false
    /// The name a person on this Mac gave the device, which only this Mac shows.
    var customName: String? = nil

    enum CodingKeys: String, CodingKey {
        case name, os
        case deviceID = "device_id"
        case autoAccept = "auto_accept"
        case allowControl = "allow_control"
        case customName = "custom_name"
    }

    /// The name given here, else the device's own, else the start of the id when neither draws
    /// anything.
    var shownName: PeerText {
        for candidate in [customName, name].compactMap({ $0 }) {
            let text = PeerText(candidate)
            if !text.plain.isEmpty {
                return text
            }
        }
        return PeerText(String(deviceID.prefix(8)))
    }

    /// The device's own name, as it sent it, for the rename field's placeholder.
    var ownName: PeerText {
        let text = PeerText(name)
        return text.plain.isEmpty ? PeerText(String(deviceID.prefix(8))) : text
    }

    var kind: Device.Kind {
        os == "windows" ? .desktop : .laptop
    }

    /// The TXT `id` of this device's record.
    var advertisedID: String {
        String(deviceID.prefix(ServiceRecord.idLength))
    }
}

extension PairedDevice {
    /// In an extension, so the memberwise initializer stays.
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        deviceID = try fields.decode(String.self, forKey: .deviceID)
        name = try fields.decode(String.self, forKey: .name)
        os = try fields.decode(String.self, forKey: .os)
        autoAccept = try fields.decode(Bool.self, forKey: .autoAccept)
        allowControl = try fields.decodeIfPresent(Bool.self, forKey: .allowControl) ?? false
        customName = try fields.decodeIfPresent(String.self, forKey: .customName)
    }
}

/// A `control_ended` event.
struct ControlEnd: Decodable, Equatable {
    let id: UInt64
    /// `controlled` on this Mac.
    let direction: String
    let state: String
    var reason: String?
    var deviceID: String?

    enum CodingKeys: String, CodingKey {
        case id, direction, state, reason
        case deviceID = "device_id"
    }
}

/// `request_json` of `osprey_send`. The core refuses unknown fields, and a nil field stays out of
/// the JSON.
struct SendRequest: Encodable, Equatable {
    let host: String
    let port: UInt16
    /// The id a look-up proved over TLS, so only that device can take the files. A DNS-SD record
    /// proves nothing.
    let deviceID: String
    var paths: [String]?
    var texts: [String]?
    var urls: [String]?
    var previewJPEG: String?
    /// A clipboard picture's PNG, in base64, alone in its request.
    var image: String?

    enum CodingKeys: String, CodingKey {
        case host, port, paths, texts, urls, image
        case deviceID = "device_id"
        case previewJPEG = "preview_jpeg"
    }
}

/// A `progress` event. `currentName` comes from the path the sender gave.
struct TransferProgress: Decodable, Equatable {
    let id: UInt64
    let bytesDone: UInt64
    let bytesTotal: UInt64
    var currentName: String?
    var secondsLeft: UInt64?

    enum CodingKeys: String, CodingKey {
        case id
        case bytesDone = "bytes_done"
        case bytesTotal = "bytes_total"
        case currentName = "current_name"
        case secondsLeft = "seconds_left"
    }
}

/// The parts of an `ended` event this app reads. `files` are final paths on this device, and
/// `texts` and `urls` are peer text. `image` is the size of a received picture, whose bytes
/// `CoreDevice` takes into `imageData` while the event's callback runs.
struct TransferEnd: Decodable, Equatable {
    let id: UInt64
    let direction: String
    let state: String
    var reason: String?
    var files: [String]?
    var texts: [String]?
    var urls: [String]?
    var image: UInt64?
    var imageData: Data?

    enum CodingKeys: String, CodingKey {
        case id, direction, state, reason, files, texts, urls, image
    }
}

/// An `ask` or `auto_accepted` event. Everything but `id`, `device_id` and `trust` is peer text.
struct IncomingAsk: Decodable, Equatable {
    struct Item: Decodable, Equatable {
        let kind: String
        var path: String?
        var content: String?
        var preview: String?
    }

    let id: UInt64
    let deviceID: String
    let senderName: String
    let trust: String
    let items: [Item]
    let totalSize: UInt64
    var previewJPEG: String?

    enum CodingKeys: String, CodingKey {
        case id, trust, items
        case deviceID = "device_id"
        case senderName = "sender_name"
        case totalSize = "total_size"
        case previewJPEG = "preview_jpeg"
    }
}

/// The events this app reads so far. See `osprey.h` for all of them.
enum CoreEvent: Equatable {
    case lookedUp(id: UInt64, DeviceInfo)
    case lookUpFailed(id: UInt64, reason: String)
    case ask(IncomingAsk)
    /// A paired device with auto-accept on. Nobody is asked.
    case autoAccepted(IncomingAsk)
    case progress(TransferProgress)
    case ended(TransferEnd)
    /// `id` is set where the code was typed.
    case paired(id: UInt64?, PairedDevice)
    /// `id` is set where the code was typed. Elsewhere any peer can cause this.
    case pairFailed(id: UInt64?, reason: String)
    /// A paired device took this Mac's keyboard and mouse.
    case controlStarted(id: UInt64, deviceID: String)
    case controlEnded(ControlEnd)
    case other

    private struct Head: Decodable {
        let event: String
        let id: UInt64?
        let reason: String?
        let deviceID: String?

        enum CodingKeys: String, CodingKey {
            case event, id, reason
            case deviceID = "device_id"
        }
    }

    init(json: String) {
        let data = Data(json.utf8)
        let decoder = JSONDecoder()
        guard let head = try? decoder.decode(Head.self, from: data) else {
            self = .other
            return
        }
        if head.event == "paired" {
            self = (try? decoder.decode(PairedDevice.self, from: data))
                .map { .paired(id: head.id, $0) } ?? .other
            return
        }
        if head.event == "pair_failed" {
            self = .pairFailed(id: head.id, reason: head.reason ?? "")
            return
        }
        guard let id = head.id else {
            self = .other
            return
        }
        switch head.event {
        case "looked_up":
            guard let info = try? decoder.decode(DeviceInfo.self, from: data) else {
                self = .other
                return
            }
            self = .lookedUp(id: id, info)
        case "look_up_failed":
            self = .lookUpFailed(id: id, reason: head.reason ?? "")
        case "ask":
            self = (try? decoder.decode(IncomingAsk.self, from: data)).map(Self.ask) ?? .other
        case "auto_accepted":
            self = (try? decoder.decode(IncomingAsk.self, from: data)).map(Self.autoAccepted) ?? .other
        case "progress":
            self = (try? decoder.decode(TransferProgress.self, from: data)).map(Self.progress) ?? .other
        case "ended":
            self = (try? decoder.decode(TransferEnd.self, from: data)).map(Self.ended) ?? .other
        case "control_started":
            self = head.deviceID.map { .controlStarted(id: id, deviceID: $0) } ?? .other
        case "control_ended":
            self = (try? decoder.decode(ControlEnd.self, from: data)).map(Self.controlEnded) ?? .other
        default:
            self = .other
        }
    }
}

/// The core counts an event as waiting until its callback returns, and refuses Asks while too
/// much waits (`MAX_BACKLOG`). So the callback returns only once main has handled the event, and
/// what waits for main waits inside the core's count instead of in main's unbounded queue.
/// `osprey_stop` on main joins the thread that waits here, so `stop` must come first.
private nonisolated final class MainHandoff: @unchecked Sendable {
    private final class Flag: @unchecked Sendable {
        var done = false
    }

    private let condition = NSCondition()
    private var stopping = false

    func run(_ work: @escaping @MainActor @Sendable () -> Void) {
        if Thread.isMainThread {
            MainActor.assumeIsolated(work)
            return
        }
        let flag = Flag()
        DispatchQueue.main.async {
            MainActor.assumeIsolated(work)
            self.condition.lock()
            flag.done = true
            self.condition.broadcast()
            self.condition.unlock()
        }
        condition.lock()
        while !flag.done && !stopping {
            condition.wait()
        }
        condition.unlock()
    }

    /// Lets every wait go, now and later. Events still reach main, without waiting.
    func stop() {
        condition.lock()
        stopping = true
        condition.broadcast()
        condition.unlock()
    }
}

/// What the core's C callbacks reach through `user_data`.
private nonisolated final class CoreCallbacks: @unchecked Sendable {
    let vault: any SecretVault
    let handoff: MainHandoff
    let onEvent: @Sendable (String) -> Void

    init(vault: any SecretVault, handoff: MainHandoff, onEvent: @escaping @Sendable (String) -> Void) {
        self.vault = vault
        self.handoff = handoff
        self.onEvent = onEvent
    }

    static func from(_ pointer: UnsafeMutableRawPointer?) -> CoreCallbacks? {
        pointer.map { Unmanaged<CoreCallbacks>.fromOpaque($0).takeUnretainedValue() }
    }
}

private nonisolated func coreEvent(_ json: UnsafePointer<CChar>?, _ userData: UnsafeMutableRawPointer?) {
    guard let json, let callbacks = CoreCallbacks.from(userData) else { return }
    callbacks.onEvent(String(cString: json))
}

private nonisolated func coreInput(
    _ id: UInt64, _ input: UnsafePointer<OspreyInput>?, _ userData: UnsafeMutableRawPointer?
) {
    guard let input, let userData else { return }
    Unmanaged<InputInjector>.fromOpaque(userData).takeUnretainedValue().handle(input.pointee)
}

private nonisolated func coreSecretGet(
    _ name: UnsafePointer<CChar>?,
    _ buffer: UnsafeMutablePointer<UInt8>?,
    _ capacity: Int,
    _ length: UnsafeMutablePointer<Int>?,
    _ userData: UnsafeMutableRawPointer?
) -> Int32 {
    guard let name, let buffer, let length, let callbacks = CoreCallbacks.from(userData) else {
        return -1
    }
    // Only "not there" may read as missing. See `SecretVault`.
    let found: Data?
    do {
        found = try callbacks.vault.read(String(cString: name))
    } catch {
        return -1
    }
    guard let value = found else { return OSPREY_SECRET_MISSING }
    guard value.count <= capacity else { return -1 }
    value.copyBytes(to: buffer, count: value.count)
    length.pointee = value.count
    return OSPREY_SECRET_FOUND
}

private nonisolated func coreSecretSet(
    _ name: UnsafePointer<CChar>?,
    _ value: UnsafePointer<UInt8>?,
    _ length: Int,
    _ userData: UnsafeMutableRawPointer?
) -> Int32 {
    guard let name, let value, let callbacks = CoreCallbacks.from(userData) else { return -1 }
    do {
        try callbacks.vault.write(String(cString: name), Data(bytes: value, count: length))
        return 0
    } catch {
        return -1
    }
}

/// Takes events from the core's thread to main. The core starts on another thread, so events can
/// reach main before `onEvent` is set, and they wait here for it.
private final class EventRelay {
    var handler: ((CoreEvent) -> Void)? {
        didSet {
            let waiting = early
            early = []
            waiting.forEach { handler?($0) }
        }
    }
    private var early: [CoreEvent] = []

    func deliver(_ event: CoreEvent) {
        if let handler {
            handler(event)
        } else {
            early.append(event)
        }
    }
}

/// The running core. Its events reach `onEvent` on the main queue, in order, and those that came
/// first wait for it to be set.
final class CoreDevice {
    struct Failure: Error {
        let code: Int32
    }

    /// What `osprey_start` gave, on its way from the start's queue to main.
    private nonisolated struct Started: @unchecked Sendable {
        let context: OpaquePointer
        let info: OspreyInfo
        let callbacks: Unmanaged<CoreCallbacks>
    }

    let port: UInt16
    let deviceID: String
    let advertisedID: String
    private var context: OpaquePointer?
    private let callbacks: Unmanaged<CoreCallbacks>
    private let relay: EventRelay
    /// Held for the core's input calls, which may still run until `osprey_stop` returns.
    private var injector: Unmanaged<InputInjector>?

    var onEvent: ((CoreEvent) -> Void)? {
        get { handler }
        set {
            handler = newValue
            relay.handler = newValue.map { handler in
                { [weak self] event in handler(self?.withImage(event) ?? event) }
            }
        }
    }
    private var handler: ((CoreEvent) -> Void)?

    /// An `ended` that brought a picture, with its bytes. The core keeps them only while the
    /// event's callback runs, and main handles each event inside that (`MainHandoff`). An event
    /// that waited in the relay, or came while stopping, is too late and keeps none.
    private func withImage(_ event: CoreEvent) -> CoreEvent {
        guard case .ended(var end) = event, let length = end.image, let context,
            length > 0, length <= 32 << 20
        else { return event }
        var data = Data(count: Int(length))
        var taken = 0
        let code = data.withUnsafeMutableBytes {
            osprey_take_image(
                context, end.id, $0.baseAddress?.assumingMemoryBound(to: UInt8.self),
                Int(length), &taken)
        }
        guard code == OSPREY_OK, taken == Int(length) else { return event }
        end.imageData = data
        return .ended(end)
    }

    /// Starts the core, off the main thread, because reading a secret can wait for a person to
    /// answer the Keychain's prompt. `done` runs on main.
    static func start(
        config: CoreConfig,
        vault: any SecretVault,
        done: @escaping @MainActor (Result<CoreDevice, Failure>) -> Void
    ) {
        guard let data = try? JSONEncoder().encode(config) else {
            done(.failure(Failure(code: OSPREY_ERR_ARGUMENT)))
            return
        }
        let json = String(decoding: data, as: UTF8.self)
        let relay = EventRelay()
        DispatchQueue.global(qos: .userInitiated).async {
            let handoff = MainHandoff()
            let holder = CoreCallbacks(vault: vault, handoff: handoff) { json in
                handoff.run {
                    relay.deliver(CoreEvent(json: json))
                }
            }
            let result = launch(json: json, holder: holder)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    done(result.map { CoreDevice($0, relay: relay) })
                }
            }
        }
    }

    private nonisolated static func launch(
        json: String, holder: CoreCallbacks
    ) -> Result<Started, Failure> {
        let callbacks = Unmanaged.passRetained(holder)
        var table = OspreyCallbacks(
            on_event: coreEvent,
            secret_get: coreSecretGet,
            secret_set: coreSecretSet,
            user_data: callbacks.toOpaque())
        var info = OspreyInfo()
        var context: OpaquePointer?
        let code = osprey_start(json, &table, &info, &context)
        guard code == OSPREY_OK, let context else {
            callbacks.release()
            return .failure(Failure(code: code))
        }
        holder.vault.started()
        return .success(Started(context: context, info: info, callbacks: callbacks))
    }

    private init(_ started: Started, relay: EventRelay) {
        context = started.context
        callbacks = started.callbacks
        self.relay = relay
        port = started.info.port
        deviceID = Self.text(started.info.device_id)
        advertisedID = Self.text(started.info.advertised_id)
    }

    func setVisible(_ visible: Bool) {
        guard let context else { return }
        _ = osprey_set_visible(context, visible)
    }

    /// Returns the id its `looked_up` or `look_up_failed` will carry, or nil when refused.
    func lookUp(_ request: LookUpRequest) -> UInt64? {
        guard let context,
            let json = try? String(decoding: JSONEncoder().encode(request), as: UTF8.self)
        else { return nil }
        var id: UInt64 = 0
        return osprey_look_up(context, json, &id) == OSPREY_OK ? id : nil
    }

    /// Starts a send and returns its id, which every later event carries, or the `OSPREY_ERR_`
    /// code. Called on main, so the id is known before main sees the first event.
    func send(_ request: SendRequest) -> Result<UInt64, Failure> {
        guard let context,
            let json = try? String(decoding: JSONEncoder().encode(request), as: UTF8.self)
        else { return .failure(Failure(code: OSPREY_ERR_ARGUMENT)) }
        var id: UInt64 = 0
        let code = osprey_send(context, json, &id)
        return code == OSPREY_OK ? .success(id) : .failure(Failure(code: code))
    }

    func cancel(_ id: UInt64) {
        guard let context else { return }
        _ = osprey_cancel(context, id)
    }

    func respond(toAsk id: UInt64, accept: Bool) {
        guard let context else { return }
        _ = osprey_respond_to_ask(context, id, accept)
    }

    /// Returns the id its `paired` or `pair_failed` will carry, or nil when refused.
    func pair(_ request: PairRequest) -> UInt64? {
        guard let context,
            let json = try? String(decoding: JSONEncoder().encode(request), as: UTF8.self)
        else { return nil }
        var id: UInt64 = 0
        return osprey_pair(context, json, &id) == OSPREY_OK ? id : nil
    }

    /// Issues a code to show, replacing any other.
    func showCode() -> String? {
        guard let context else { return nil }
        var code = [CChar](repeating: 0, count: Int(OSPREY_CODE_SIZE))
        guard osprey_pair_show_code(context, &code) == OSPREY_OK else { return nil }
        return Self.text(code)
    }

    func hideCode() {
        guard let context else { return }
        _ = osprey_pair_hide_code(context)
    }

    /// The paired devices, or nil when the list cannot be read.
    func pairedDevices() -> [PairedDevice]? {
        guard let context else { return nil }
        var buffer = [CChar](repeating: 0, count: 4096)
        var length = 0
        var code = osprey_list_peers(context, &buffer, buffer.count, &length)
        // Another pairing can grow the list between the two calls.
        while code == OSPREY_ERR_BUFFER_TOO_SMALL {
            buffer = [CChar](repeating: 0, count: length + 4096)
            code = osprey_list_peers(context, &buffer, buffer.count, &length)
        }
        guard code == OSPREY_OK else { return nil }
        let json = Data(buffer.prefix(length).map { UInt8(bitPattern: $0) })
        return try? JSONDecoder().decode([PairedDevice].self, from: json)
    }

    func forget(_ deviceID: String) -> Bool {
        guard let context else { return false }
        return osprey_forget_peer(context, deviceID) == OSPREY_OK
    }

    func setAutoAccept(_ deviceID: String, _ on: Bool) -> Bool {
        guard let context else { return false }
        return osprey_set_auto_accept(context, deviceID, on) == OSPREY_OK
    }

    func setDestination(_ path: String) {
        guard let context else { return }
        _ = osprey_set_destination(context, path)
    }

    /// Names a paired device on this Mac only; nil gives it its own name back.
    func setName(_ deviceID: String, _ name: String?) -> Bool {
        guard let context else { return false }
        if let name {
            return osprey_set_peer_name(context, deviceID, name) == OSPREY_OK
        }
        return osprey_set_peer_name(context, deviceID, nil) == OSPREY_OK
    }

    /// Where control input goes. Set once.
    func setInput(_ injector: InputInjector) {
        guard let context, self.injector == nil else { return }
        let held = Unmanaged.passRetained(injector)
        if osprey_set_input(context, coreInput, held.toOpaque()) == OSPREY_OK {
            self.injector = held
        } else {
            held.release()
        }
    }

    func setControllable(_ on: Bool) {
        guard let context else { return }
        _ = osprey_set_controllable(context, on)
    }

    func setAllowControl(_ deviceID: String, _ on: Bool) -> Bool {
        guard let context else { return false }
        return osprey_set_allow_control(context, deviceID, on) == OSPREY_OK
    }

    /// Stops the core. Blocks for up to 3 s while transfers report.
    func stop() {
        guard let context else { return }
        self.context = nil
        callbacks.takeUnretainedValue().handoff.stop()
        if osprey_stop(context) == OSPREY_OK {
            callbacks.release()
            injector?.release()
            injector = nil
        }
    }

    private static func text<T>(_ field: T) -> String {
        withUnsafeBytes(of: field) { bytes in
            String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
        }
    }

    private static func text(_ field: [CChar]) -> String {
        String(decoding: field.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }
}
