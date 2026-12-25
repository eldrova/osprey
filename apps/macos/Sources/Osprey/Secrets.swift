import Foundation
import Security

/// Where the device's private key and certificate live, behind `SecretStore`. Both calls run on
/// the thread of `osprey_start`, and only during it.
///
/// A `nil` read means there is no such secret, so the core makes a new identity. Everything else
/// that goes wrong must throw: a read that is refused and comes back empty would quietly make a
/// new device, and every pairing would be lost.
nonisolated protocol SecretVault: Sendable {
    func read(_ name: String) throws -> Data?
    func write(_ name: String, _ value: Data) throws
    /// `osprey_start` succeeded, on its thread, after every read and write of the start.
    func started()
}

nonisolated extension SecretVault {
    func started() {}
}

/// Forgets everything with the process. For a second instance on one Mac: scripts/check-discovery.sh
/// needs two identities, and a Keychain prompt would hold a probe until its watchdog ends it.
nonisolated final class MemoryVault: SecretVault, @unchecked Sendable {
    /// Used only on the thread of `osprey_start`.
    private var values: [String: Data] = [:]

    func read(_ name: String) throws -> Data? {
        values[name]
    }

    func write(_ name: String, _ value: Data) throws {
        values[name] = value
    }
}

/// The Keychain calls `KeychainVault` makes, so tests reach every status with no Keychain.
nonisolated struct KeychainCalls: Sendable {
    var copy: @Sendable (_ query: [CFString: Any]) -> (OSStatus, Data?)
    var update: @Sendable (_ query: [CFString: Any], _ changes: [CFString: Any]) -> OSStatus
    var add: @Sendable (_ attributes: [CFString: Any]) -> OSStatus
    var delete: @Sendable (_ query: [CFString: Any]) -> OSStatus

    static let system = KeychainCalls(
        copy: { query in
            var result: CFTypeRef?
            let status = SecItemCopyMatching(query as CFDictionary, &result)
            return (status, result as? Data)
        },
        update: { SecItemUpdate($0 as CFDictionary, $1 as CFDictionary) },
        add: { SecItemAdd($0 as CFDictionary, nil) },
        delete: { SecItemDelete($0 as CFDictionary) })
}

/// A generic password per secret, in the login keychain. The data protection keychain needs an
/// entitlement an ad-hoc signature cannot have.
///
/// Such an item trusts the signature that made it, and an ad-hoc signature changes with each
/// build, so a rebuilt app gets the system's access prompt. That can hold the call for as long as
/// a person takes, which is why the core starts off the main thread.
nonisolated struct KeychainVault: SecretVault {
    struct Failure: Error, Equatable {
        let status: OSStatus
    }

    static let service = "com.eldrova.osprey"

    var service = Self.service
    var calls = KeychainCalls.system

    private func item(_ name: String) -> [CFString: Any] {
        [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrAccount: name,
        ]
    }

    func read(_ name: String) throws -> Data? {
        var query = item(name)
        query[kSecReturnData] = true
        query[kSecMatchLimit] = kSecMatchLimitOne
        let (status, data) = calls.copy(query)
        switch status {
        case errSecSuccess:
            guard let data else { throw Failure(status: errSecDecode) }
            return data
        case errSecItemNotFound:
            return nil
        default:
            throw Failure(status: status)
        }
    }

    func write(_ name: String, _ value: Data) throws {
        let updated = calls.update(item(name), [kSecValueData: value])
        if updated == errSecSuccess {
            return
        }
        guard updated == errSecItemNotFound else { throw Failure(status: updated) }
        var attributes = item(name)
        attributes[kSecValueData] = value
        let added = calls.add(attributes)
        guard added == errSecSuccess else { throw Failure(status: added) }
    }

    /// For the one check that runs against the real Keychain. The app has no use for this.
    func remove(_ name: String) throws {
        let status = calls.delete(item(name))
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw Failure(status: status)
        }
    }
}

/// The identity's secrets in one Keychain item, so a rebuilt app asks for access to one item, not
/// two: each item of another build's signature costs an access prompt and a partition prompt.
///
/// The item `identity` holds a binary property list of name to data. A secret it does not hold is
/// read from its own item, as builds before this one kept it, and once a start has worked those go
/// into `identity`, which is read back before it is trusted. The old items are never deleted, so
/// a failed or partial move leaves the next start where this one was. One instance serves one
/// start, on the thread of `osprey_start`.
nonisolated final class IdentityVault: SecretVault, @unchecked Sendable {
    static let account = "identity"

    private let keychain: KeychainVault
    /// The `identity` item's secrets once read; nil before the first read and when it is missing.
    private var bundle: [String: Data]?
    private var bundleRead = false
    /// Secrets read from their own items in this start.
    private var moved: [String: Data] = [:]

    init(keychain: KeychainVault = KeychainVault()) {
        self.keychain = keychain
    }

    func read(_ name: String) throws -> Data? {
        if let value = try loadBundle()?[name] {
            return value
        }
        let value = try keychain.read(name)
        if let value {
            moved[name] = value
        }
        return value
    }

    func write(_ name: String, _ value: Data) throws {
        var all = try loadBundle() ?? [:]
        all[name] = value
        try keychain.write(Self.account, Self.encode(all))
        bundle = all
        moved[name] = nil
    }

    /// Moves what this start read from the old items into `identity`. A failure changes nothing
    /// the next start relies on, since the old items stay.
    func started() {
        guard !moved.isEmpty, let current = try? loadBundle() ?? [:] else { return }
        let all = current.merging(moved) { _, old in old }
        do {
            try keychain.write(Self.account, Self.encode(all))
            guard let back = try keychain.read(Self.account), try Self.decode(back) == all else {
                return
            }
            bundle = all
            moved = [:]
        } catch {
            return
        }
    }

    private func loadBundle() throws -> [String: Data]? {
        if !bundleRead {
            bundle = try keychain.read(Self.account).map(Self.decode)
            bundleRead = true
        }
        return bundle
    }

    static func encode(_ secrets: [String: Data]) throws -> Data {
        try PropertyListSerialization.data(fromPropertyList: secrets, format: .binary, options: 0)
    }

    /// An item that does not decode is a failure, never a missing identity.
    static func decode(_ data: Data) throws -> [String: Data] {
        let list = try? PropertyListSerialization.propertyList(from: data, format: nil)
        guard let secrets = list as? [String: Data] else {
            throw KeychainVault.Failure(status: errSecDecode)
        }
        return secrets
    }
}
