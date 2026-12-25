import dnssd

/// Advertises the core's listening port.
///
/// The core owns the socket, so this goes through `DNSServiceRegister`, which takes any port,
/// and not `NWListener`, which advertises only a port of its own. All of it runs on the main
/// queue, and nothing runs between events.
final class ServiceAdvertiser {
    private let port: UInt16
    private var service: DNSServiceRef?
    /// A new value replaces the TXT record on the network.
    var record: ServiceRecord {
        didSet { updateTXT() }
    }
    /// Gets 0 once the record is on the network, or a `DNSServiceErrorType`.
    var onResult: ((DNSServiceErrorType) -> Void)?

    init(port: UInt16, record: ServiceRecord) {
        self.port = port
        self.record = record
    }

    func start() {
        stop()
        let data = record.txt.data
        var ref: DNSServiceRef?
        let status = data.withUnsafeBytes { bytes in
            DNSServiceRegister(
                // The instance is the id. Left empty it would be the computer name, and FR-3
                // keeps names off the network.
                &ref, 0, 0, record.id, ServiceType.name, nil, nil, port.bigEndian,
                UInt16(bytes.count), bytes.baseAddress,
                { _, _, error, _, _, _, context in
                    guard let context else { return }
                    MainActor.assumeIsolated {
                        Unmanaged<ServiceAdvertiser>.fromOpaque(context)
                            .takeUnretainedValue().finished(error)
                    }
                },
                Unmanaged.passUnretained(self).toOpaque())
        }
        guard status == kDNSServiceErr_NoError, let ref else {
            onResult?(status)
            return
        }
        service = ref
        let attached = DNSServiceSetDispatchQueue(ref, .main)
        if attached != kDNSServiceErr_NoError {
            stop()
            onResult?(attached)
        }
    }

    private func updateTXT() {
        guard let service else { return }
        let data = record.txt.data
        let status = data.withUnsafeBytes { bytes in
            DNSServiceUpdateRecord(service, nil, 0, UInt16(bytes.count), bytes.baseAddress, 0)
        }
        if status != kDNSServiceErr_NoError {
            onResult?(status)
        }
    }

    /// Takes the record off the network. No callback follows.
    func stop() {
        if let service {
            DNSServiceRefDeallocate(service)
            self.service = nil
        }
    }

    private func finished(_ error: DNSServiceErrorType) {
        if error != kDNSServiceErr_NoError {
            stop()
        }
        onResult?(error)
    }
}
