import Foundation
import dnssd

/// One lookup of a service's host and port, through `DNSServiceResolve`.
///
/// An `NWConnection` to the browse result would also give them, but it opens a bare TCP
/// connection that takes a handshake place in the peer's core.
final class ServiceResolver {
    struct Target: Equatable {
        let host: String
        let port: UInt16
    }

    /// A resolve never ends by itself when the peer has gone.
    private static let limit: TimeInterval = 5

    private var service: DNSServiceRef?
    private var deadline: DispatchWorkItem?
    private var done: ((Target?) -> Void)?

    /// `done` runs once, on the main queue, with nil on a failure. Keep this object until then.
    func start(_ name: ServiceName, done: @escaping (Target?) -> Void) {
        self.done = done
        var ref: DNSServiceRef?
        let status = DNSServiceResolve(
            &ref, 0, 0, name.name, name.type, name.domain,
            { _, _, _, error, _, host, port, _, _, context in
                guard let context else { return }
                let target =
                    error == kDNSServiceErr_NoError
                    ? host.map { Target(host: String(cString: $0), port: UInt16(bigEndian: port)) }
                    : nil
                MainActor.assumeIsolated {
                    Unmanaged<ServiceResolver>.fromOpaque(context)
                        .takeUnretainedValue().finish(target)
                }
            },
            Unmanaged.passUnretained(self).toOpaque())
        guard status == kDNSServiceErr_NoError, let ref,
            DNSServiceSetDispatchQueue(ref, .main) == kDNSServiceErr_NoError
        else {
            if let ref {
                DNSServiceRefDeallocate(ref)
            }
            DispatchQueue.main.async { [weak self] in self?.finish(nil) }
            return
        }
        service = ref
        let deadline = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated { self?.finish(nil) }
        }
        self.deadline = deadline
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.limit, execute: deadline)
    }

    /// Drops the lookup without calling `done`.
    func cancel() {
        done = nil
        finish(nil)
    }

    private func finish(_ target: Target?) {
        deadline?.cancel()
        deadline = nil
        if let service {
            DNSServiceRefDeallocate(service)
            self.service = nil
        }
        let done = self.done
        self.done = nil
        done?(target)
    }
}
