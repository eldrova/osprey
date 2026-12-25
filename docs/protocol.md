# Osprey wire protocol, version 1

Status: normative. Written by US-002 on 2026-11-01. The Rust types in `osprey-core::wire` (US-003), the sender and receiver (US-009 to US-012) and the Swift code behind `osprey-ffi` all follow this file. A change to the wire format needs a new protocol version.

Terms: MUST, MUST NOT and MAY follow RFC 2119. MiB is 1,048,576 bytes. KiB is 1,024 bytes.

## 1. Discovery

- Service type: `_osprey._tcp`, advertised through the native OS API on each platform (FR-1).
- The advertised port is the TLS listener port.
- A device serves only connections from the local network: loopback, the private IPv4 ranges (RFC 1918), link-local, and IPv6 unique-local addresses. It closes any other before the TLS handshake. Carrier-grade NAT space (100.64.0.0/10) is refused too.
- Discovery is event-driven. This protocol adds no periodic packets (FR-2).
- The service instance name is the TXT `id`, because the default on both platforms is the computer name and FR-3 keeps names off the network. A browser MUST take a peer's identity from the TXT `id`, not from the instance name, which DNS-SD can rename.
- A TXT record proves nothing. Before showing a peer's name, a device connects, compares the certificate fingerprint with the TXT `id`, runs `Discover` and closes. Section 8 lets a sender only look.

TXT record keys. Each entry is an ASCII `key=value` string.

| Key | Value | Meaning |
|---|---|---|
| `v` | decimal protocol version, `1` | Protocol version. |
| `id` | 16 lowercase hex characters | Advertised device id: the first 16 characters of the device id. The device id is the lowercase hex SHA-256 digest of the device's own TLS certificate in DER form, 64 characters (section 2). Chosen by this spec, and US-004 MUST derive it this way. |
| `vis` | `e` or `p` | `e`: visible to everyone, the 10-minute visible mode is on. `p`: paired devices only. |

The TXT record MUST NOT contain the device name, the model or any other identifying text (FR-3). Names are exchanged in `Discover`, inside TLS.

## 2. Transport

- TLS 1.3 only (FR-4). Both sides present a certificate.
- Peers are checked by certificate pinning, not by a CA chain. The certificate fingerprint is the SHA-256 digest of the DER certificate, as 64 lowercase hex characters. It is also the device id (section 1), and the TXT `id` is its first 16 characters.
- A receiver treats a peer as paired only when its fingerprint is pinned (FR-6). A pinned device that presents a different fingerprint is refused.
- Session tickets and early data are off on both sides (US-005). Every connection runs a full handshake, so both certificate checks run on every connection.
- Each connection carries exactly one exchange: either one pairing exchange or one transfer session. Both begin with `Discover`, and the connection closes when the exchange ends.

## 3. Framing

Every frame is a 4-byte unsigned big-endian length `N`, followed by `N` bytes.

There are two frame kinds. The bytes do not say which kind a frame is. The receiver knows from its session state which kind it expects.

| Kind | Body | Limit | Legal when |
|---|---|---|---|
| Control frame | UTF-8 JSON object (RFC 8259) | `1 <= N <= 1,048,576` | Any state, as listed in section 5. |
| Data frame (`Chunk`, section 5.6a) | Raw file bytes, no encoding | `1 <= N <= 1,048,576` | Only in the Data phase, inside the item that is open (section 6). |
| Break | Nothing | `N = 0` | Only where a data frame is due, from a sender that gives up on the open item. |

Rules:

- The receiver checks `N` before it allocates the body. `N > 1,048,576` is a protocol error, and so is `N = 0` anywhere but where a data frame is due.
- A control frame where no `Ask` may come is at most 4,096 bytes, on both sides, and a larger `N` is a protocol error, checked from the header. Every message but `Ask` fits at its field limits. `Ask` keeps the full limit only from a peer that may ask (section 5.3, `accepting`): paired, or any peer in visible mode. Decoding can take many times a frame's size in memory, and this keeps that small before anything is trusted.
- A break tells the receiver that the bytes it expected will not come, and that the next frame is a control frame. That frame MUST be `Cancel`. Anything else after a break is a protocol error. Without a break, a `Cancel` sent inside an item would be read as file bytes.
- A receiver never reads a data frame where it expects a control frame, and never reads a control frame where it expects data.
- A protocol error closes the connection and ends the session as `failed`. The peer MAY send `Cancel` first.

## 4. Message envelope and value types

- Every control frame is a JSON object with a `type` string. The value MUST be one of the names in section 5. A missing or unknown `type` is a protocol error. It MUST NOT panic.
- Field names are snake_case.
- An optional field is absent when unused. `null` is invalid for every field.
- Receivers ignore unknown fields in known messages, so optional fields can be added later.

Value types:

| Type | Encoding |
|---|---|
| `string` | UTF-8. The byte limit is stated per field. |
| `bool` | JSON `true` or `false`. |
| `u32`, `u64` | JSON integers in range. |
| `i64` | JSON integer, signed. |
| `uuid` | Canonical lowercase form, 8-4-4-4-12 hex, 36 characters. |
| `base64` | Standard alphabet with padding (RFC 4648 section 4). |

## 5. Messages

Direction is given as sender to receiver, where the sender is the device that starts the connection.

### 5.1 Path rules for item paths

Used by `file` and `dir` items. The receiver checks every path with the US-008 guard (FR-20). A path is rejected if any of these hold:

- empty, absolute, or starts with `/`
- contains `\`, `:`, any of `< > " | ? *`, NUL, or any control character (U+0000 to U+001F, U+007F to U+009F)
- contains a Unicode format character (category Cf, as of Unicode 16), such as the bidi controls U+202A to U+202E and U+2066 to U+2069, the zero-width characters U+200B to U+200D, U+FEFF, U+00AD and the tags. The joiners U+200C and U+200D are refused too: a name is not prose, and `photo` U+202E `gpj.exe` shows as `photoexe.jpg` in Explorer and Finder. The sender refuses such a name before Ask
- has a drive letter or is a UNC path
- has an empty component, a `.` component, or a `..` component
- has a component that ends in a dot or a space
- has a component over 255 UTF-16 units after normalization, the limit on both APFS and NTFS
- is over 1,024 bytes of UTF-8 after normalization, counting the whole path with its `/` separators. 1,024 bytes is allowed. The sender refuses such a path before Ask, and the receiver refuses the Ask with `invalid_ask`
- has a component that is a Windows reserved device name (CON, CONIN$, CONOUT$, PRN, AUX, NUL, COM and LPT followed by one of 0 to 9, ¹, ², ³), with or without extension, in any case, ignoring spaces before the extension

Paths are separated by `/`, and each component is NFC-normalized UTF-8. Two items may differ only by case. That is allowed, and the receiver gives them distinct names (US-008).

The receiver normalizes a path to NFC before it checks these rules, so an NFD path from macOS is not refused. Names that collide after normalization, ignoring case, are handled per folder:

- The same `dir` path, or a folder implied by a `file` path, is one folder.
- Every `file` item gets its own name, so a repeated file path is numbered as `name (2).ext`.
- A file and a folder with one name get distinct names, and the second is numbered. A later item under that folder follows the assigned name.
- A numbered name is at most 255 UTF-16 units. The part before the extension gives way, and an extension over 127 units, dot included, counts as part of that name.

### 5.2 Discover (sender to receiver)

| Field | Type | Rule |
|---|---|---|
| `type` | `"Discover"` | |
| `version` | `u32` | MUST be `1`. |

If `version` is not `1`, the receiver sends `Cancel` with reason `version` and closes.

### 5.3 DiscoverResponse (receiver to sender)

| Field | Type | Rule |
|---|---|---|
| `type` | `"DiscoverResponse"` | |
| `version` | `u32` | `1`. |
| `name` | `string` | 1 to 255 bytes. The device name shown to the user. |
| `model` | `string` | 1 to 255 bytes. |
| `os` | `string` | `"macos"` or `"windows"`. |
| `trust` | `string` | `"paired"` if the sender's fingerprint is pinned here, otherwise `"unpaired"`. |
| `media` | object | `{ "heif": bool, "image": bool }`. `heif` is `true` if the device can decode HEIF. When `false`, the sender converts HEIC to JPEG before `Ask` (FR-18). `image` is optional: `true` if the device takes an `image` item. Absent means `false`, and a sender leaves it out when `false`. `null` is refused. |
| `accepting` | `bool` | `true` if this device would consider an `Ask` from this sender now. That means the sender is paired, or the device is in visible mode. |
| `control` | `bool`, optional | `true` if this device would take a control session (section 5.11) from this sender now: the sender is paired, its record allows control, and the device can post input. Absent means `false`, and a sender leaves it out when `false`. `null` is refused. |

The receiver answers `Discover` from any peer that completes TLS. The sender MUST NOT send `Ask` when `accepting` is `false`, nor an `Ask` with an `image` item when `media.image` is not `true`.

A receiver tells its real `name` and `model` only to a peer that may go on: a paired peer, any peer while visible mode is on, or any peer while a pairing code is on show. Any other peer gets the first 8 characters of the receiver's device id in both fields, which the TXT `id` already carries. Pairing still matches, because a peer that can reach `PairStart` heard the real name.

### 5.4 Ask (sender to receiver)

| Field | Type | Rule |
|---|---|---|
| `type` | `"Ask"` | |
| `transfer_id` | `uuid` | Generated by the sender. |
| `sender_name` | `string` | 1 to 255 bytes. |
| `items` | array of Item | At least one item. |
| `total_size` | `u64` | Sum of `size` over all `file`, `text` and `image` items. `dir` and `url` items add nothing. The receiver recomputes the sum and refuses the Ask on a mismatch. |
| `preview_jpeg` | `base64` | Optional. Decodes to a JPEG of at most 65,536 bytes, which starts with `FF D8 FF`. Sent for images and videos only. |

The whole Ask is one control frame, so it MUST NOT exceed 1,048,576 bytes encoded. A sender that would exceed this refuses to send, with a clear error.

Item object:

| Field | Type | Rule |
|---|---|---|
| `id` | `string` | 1 to 32 bytes, unique within the Ask. Decimal indexes such as `"1"` and `"2"` are recommended. |
| `kind` | `string` | `"file"`, `"dir"`, `"text"`, `"url"` or `"image"`. |
| `path` | `string` | Required for `file` and `dir`. Forbidden for `text`, `url` and `image`. Follows section 5.1. |
| `size` | `u64` | Required for `file`, `text` and `image`, and it is the byte size. Forbidden for other kinds. For `text` it is at most 1,048,576, and the `text` items of one Ask add up to at most 4,194,304. For `image` it is 33 to 33,554,432. |
| `content` | `string` | Required for `url`, forbidden for other kinds. The URL as UTF-8, at most 2,048 bytes. |
| `preview` | `string` | Required for `text`, forbidden for other kinds. Empty when the text is 256 bytes or less, which a sender MUST follow, because a preview would hold the whole text. For a longer text, the start of it, at most 256 bytes, cut on a UTF-8 character boundary. |
| `mtime` | `i64` | Optional, for `file` and `dir`. Unix seconds in UTC. The receiver restores it on the written file (US-009). |

Per kind:

- `file`: `path` and `size` required. The sender declares it with its exact size.
- `dir`: `path` required. An empty folder is a `dir` item with no children. Every file inside a folder is declared as its own `file` item, with a path that begins with the folder path.
- `text`: `size` and `preview` required. The full UTF-8 text is sent in the Data phase, after the accept, like a file. The receiver holds it in memory, checks that it is valid UTF-8, delivers it as a session event and never writes it as a file (US-013).
- `image`: `size` required. One picture from a clipboard, as a PNG file. An `image` item is the only item of its Ask, because a clipboard holds one thing. The PNG bytes are sent in the Data phase, after the accept, like a file. The receiver holds them in memory, checks the PNG header below once the item is whole, delivers them as a session event and never writes them as a file. The receiver decodes them only with the platform's PNG decoder, and only after the header check passes. The header check, which the sender also runs before `Ask`: the bytes start with the PNG signature `89 50 4E 47 0D 0A 1A 0A`, followed by an `IHDR` chunk of length 13; width and height are each 1 to 16,384, and width times height is at most 33,554,432, since a small PNG can decode to gigabytes; bit depth and colour type are a pair PNG allows; compression and filter method are 0 and the interlace method is 0 or 1. The chunk's CRC is left to the decoder.
- `url`: `content` required. It MUST be an `http` or `https` URL with a host and no `user@` part before the host, its authority (the part between `://` and the first `/`, `?` or `#`) is ASCII, and it holds no backslash and no whitespace, control or Unicode format (category Cf) character. Each of these can make a link read differently from where it goes: a format character reorders or hides text, a `user@` part puts a host a person reads first in front of the real one, parsers disagree on a backslash, which a browser reads as a slash, and a non-ASCII authority can hold a lookalike slash or letter. A path may hold any script. Other schemes are invalid. It is inline because the user needs it to decide.

Only `preview`, `preview_jpeg` and URLs reach the receiver before an accept. They are small by design, and the receiver shows them only to help the user decide. A receiver passes `preview_jpeg` on to be decoded only when the sender is paired. A stranger's, in visible mode, is dropped, so no image parser sees peer bytes before a person accepts.

The receiver refuses an Ask with reason `invalid_ask` when any of these hold: `transfer_id` is not a `uuid`; a string is over its limit; the items are empty; an id is duplicated; a kind is unknown; a required field is missing; a forbidden field is present; a path breaks section 5.1; a `url` is not http or https, has no host, has a `user@` part or a non-ASCII authority, or holds a backslash or a whitespace, control or Unicode format (category Cf) character; a `preview` is longer than its item's `size`; the `text` items add up to more than 4,194,304 bytes; an `image` item's `size` is out of range; an `image` item shares its Ask with any other item; or `total_size` does not match.

### 5.5 AskResponse (receiver to sender)

| Field | Type | Rule |
|---|---|---|
| `type` | `"AskResponse"` | |
| `accepted` | `bool` | |
| `reason` | `string` | Present only when `accepted` is `false`. Absent when `accepted` is `true`. |

Values of `reason`:

| Value | Meaning |
|---|---|
| `declined` | The user declined. |
| `insufficient_storage` | Free space on the destination volume is below `total_size` plus 64 MiB (67,108,864 bytes) (US-009). An Ask of only `text` and `url` items, or of one `image` item, writes nothing, so this is not checked for it. |
| `not_allowed` | The sender is unpaired and the receiver is not in visible mode (FR-7). |
| `invalid_ask` | The Ask failed the checks in section 5.4. |
| `busy` | The receiver's app is too far behind on its events to take another Ask, or this Ask's `image` would hold more than 67,108,864 bytes of images in memory across the receives running at once. The sender may try later. |

After `accepted` is `false`, both sides end the session. Each side's outcome is in section 6.

The receiver checks `not_allowed` first, at the moment the Ask arrives, because visible mode can end after `DiscoverResponse` and a sender can ignore `accepting`. A peer that may not ask gets `not_allowed` whatever it sent, and no prompt is shown.

### 5.6 FileStart (sender to receiver)

| Field | Type | Rule |
|---|---|---|
| `type` | `"FileStart"` | |
| `item_id` | `string` | Names a declared `file`, `text` or `image` item that has not started yet. |
| `size` | `u64` | MUST equal the item's declared `size`. |

After `FileStart`, the sender sends data frames whose lengths sum to exactly `size` (section 6). An empty `file` item sends `FileStart` with `size` `0` and no data frames.

### 5.6a Chunk (sender to receiver, data frame)

`Chunk` is the data frame from section 3. It has no JSON envelope and is not a control message, so it has no `type`. It is raw file bytes, `1 <= N <= 1,048,576`. A chunk is legal only after `FileStart` for a declared `file`, `text` or `image` item, and only until that item's `size` is reached. The chunk lengths of one item sum to its `size`, unless a break (section 3) ends the item early.

### 5.7 Complete (sender to receiver)

| Field | Type | Rule |
|---|---|---|
| `type` | `"Complete"` | |
| `transfer_id` | `uuid` | Equals the Ask's `transfer_id`. |

Sent after the last data frame of the last declared item. The receiver rejects `Complete` if any declared item has not received its full data.

### 5.8 Ack (receiver to sender)

| Field | Type | Rule |
|---|---|---|
| `type` | `"Ack"` | |
| `transfer_id` | `uuid` | Equals the Ask's `transfer_id`. |
| `status` | `string` | `"ok"` or `"failed"`. `"ok"` is sent only when section 7 has finished. |

### 5.9 Cancel (either side, at any time)

| Field | Type | Rule |
|---|---|---|
| `type` | `"Cancel"` | |
| `reason` | `string` | `"user"`, `"timeout"`, `"error"` or `"version"`. |

On receipt, the peer stops sending data, deletes its temp files and closes. On a link of at least 1 MiB/s it reports `cancelled` within 2 seconds (US-012). The connection is closed after `Cancel` is sent or received.

A sender inside an item, where the receiver expects a data frame, sends a break first (section 3). An item is left once its last data frame is sent, so an empty file has no inside, and a sender between items sends `Cancel` alone. This holds for every reason, including `error`.

A receiver that sends `Cancel` during the Data phase MUST go on reading and discarding until the sender closes, for at most 2 seconds, and only then close. A close with data unread makes TCP send a reset, and a reset can destroy the `Cancel` before the sender reads it. The reads also free a sender blocked in a write, which cannot look for a `Cancel` until the write ends. The receiver reports first, once its temp folder is gone, because these reads can use all of the 2 seconds it has to report.

Once the sender has sent `Complete`, or the receiver has read it, a person's cancel has no effect and the transfer runs to `Ack`. The receiver is moving files into place by then, and the two sides could otherwise end as `cancelled` and `done`.

### 5.10 Pairing

These run on a pairing connection, after `Discover` and `DiscoverResponse`. The device that starts the connection is the initiator, where the user types the code. The other device is the responder, which shows the code.

| Message | Sender | Fields |
|---|---|---|
| `PairStart` | Initiator | `type` `"PairStart"`, `pake_msg`: `base64`, the SPAKE2 message from the initiator; `name`: `string`, 1 to 255 bytes, the initiator's device name; `os`: `string`, `"macos"` or `"windows"`. |
| `PairMessage` | Responder | `type` `"PairMessage"`, `pake_msg`: `base64`, the SPAKE2 message from the responder. |
| `PairConfirm` | Both sides | `type` `"PairConfirm"`, `mac`: `base64`, the 32-byte key-confirmation MAC. |

`PairStart` carries `name` and `os` because `Discover` does not, and the responder must pin them.

Order:

```
Initiator                                         Responder
  Discover                              ------------>
                                        <------------  DiscoverResponse
  PairStart                             ------------>  counts one attempt
                                        <------------  PairMessage
  PairConfirm (initiator MAC)           ------------>  verifies, spends the code, pins
                                        <------------  PairConfirm (responder MAC)
  verifies, pins
```

The initiator proves the code first. The responder sends nothing that depends on the code until that proof verifies.

Code:

- The code is six ASCII digits, drawn uniformly from `000000` to `999999`. Leading zeros count.
- It is valid for 120 seconds and is single-use.
- The responder counts an attempt when `PairStart` arrives, whatever happens next, so an attempt abandoned before its MAC is still spent. One code allows 3 attempts. A later `PairStart` is refused, even with the right code.
- The code state outlives each connection, because attempts span connections.

Key exchange:

- SPAKE2 over the Ed25519 group, as the `spake2` crate version 0.4 defines it, roles A and B.
- Password: the six ASCII bytes of the code.
- Identity A: the ASCII device id of the initiator. Identity B: the ASCII device id of the responder. Each side uses its own device id and the fingerprint of the certificate TLS verified. They are in SPAKE2 because the TLS 1.3 exporter does not cover the client certificate.
- `K`: the 32-byte SPAKE2 output.

Key schedule:

- `exporter`: 32 bytes from the TLS exporter (RFC 8446 section 7.5), label `EXPERIMENTAL-osprey-pairing-v1`, no context value. The `EXPERIMENTAL` prefix is the one RFC 5705 section 4 allows without registration.
- `prk` = HKDF-Extract with SHA-256, salt `exporter`, input `K`.
- `key_i` = HKDF-Expand(`prk`, `osprey pairing initiator confirm`, 32).
- `key_r` = HKDF-Expand(`prk`, `osprey pairing responder confirm`, 32).
- `transcript` = SHA-256 over these fields in order, each prefixed with its byte length as a u32 big-endian: `osprey-pairing-v1`, the decoded initiator SPAKE2 message, the decoded responder SPAKE2 message, the initiator's name, the initiator's OS string, the responder's name, the responder's OS string.
- The initiator's `mac` is HMAC-SHA-256(`key_i`, `transcript`). The responder's `mac` is HMAC-SHA-256(`key_r`, `transcript`).

MACs are compared in constant time.

Because `exporter` salts the keys, a relay between two TLS sessions fails key confirmation even when it passes every message along unchanged and the code is right. It does not help against someone who knows the code and pairs directly: that device simply pairs.

Outcomes:

- A pairing succeeds only when each side verifies the peer's `mac`. Then each side pins the fingerprint of the certificate TLS verified, the peer's name and its OS, with auto-accept off.
- A wrong code fails on both sides and pins nothing. The responder sends `Cancel` with reason `error` and closes, and the initiator reports failure.
- A dead code (expired, used, or out of attempts) gets `Cancel` with reason `error` in reply to `PairStart`.
- The responder pins before it sends its `PairConfirm`, so a store failure leaves neither side paired. If that last message is lost, only the responder has pinned, a peer that proved the code. The initiator reports failure and the user pairs again.

### 5.11 Control

A control session lets one device drive the other's keyboard and mouse. It runs on its own connection, after `Discover` and `DiscoverResponse`. The controlling device sends; the controlled device posts what arrives as its own input. Only the Windows app controls and only the macOS app is controlled in this version, but the messages name no OS.

| Message | Sender | Fields |
|---|---|---|
| `ControlStart` | Controlling | `type` `"ControlStart"`, nothing else. |
| `ControlResponse` | Controlled | `type` `"ControlResponse"`, `accepted`: `bool`; `reason`: present only when `accepted` is `false`, a string of section 5.5. This version refuses with `not_allowed`. |

Rules:

- The controlling device sends `ControlStart` only when `DiscoverResponse.control` was `true`. A device built before this section treats `ControlStart` as an unknown message and closes.
- The controlled device decides again at `ControlStart`, from the fingerprint TLS verified, as it does at `Ask`: the peer must be paired, its record must allow control, and the device must be able to post input. Otherwise it answers `accepted` `false` with `not_allowed` and closes. An unpaired peer is refused even in visible mode.
- After `accepted` `true`, the controlling device sends only data frames, each holding 1 to 256 input events of 12 bytes. Anything else in a frame, or a frame that is not a whole number of events, is a protocol error and ends the session.
- The controlling device sends a `heartbeat` event when it has sent nothing for 1 s. The controlled device ends the session when no frame arrives for 5 s (section 8), and sends `Cancel` with reason `timeout`.
- The controlling device ends the session with a break (section 3) followed by `Cancel` with reason `user`. The controlled device ends it with `Cancel`, which the controlling device reads between its writes.
- When a session ends in any way, the controlled device lets go of every key and button that an event put down and no event let up.
- Moves that queue up while a write is under way go as one move, the sum of their steps.

An input event is 12 bytes. Byte 0 is the kind; the other fields are little-endian; bytes no field uses are zero, and a non-zero one is a protocol error.

| Kind | Byte 0 | Fields |
|---|---|---|
| `move` | 1 | bytes 4 to 7 `dx`, bytes 8 to 11 `dy`: `i32` each, the pointer's step in the controlling device's pixels after its own acceleration, at most 100,000 either way. |
| `button` | 2 | byte 1 the button: 0 left, 1 right, 2 middle, 3 back, 4 forward; byte 2 `1` down or `0` up. |
| `wheel` | 3 | bytes 4 to 7 `dx`, bytes 8 to 11 `dy`: `i32` each, in 1/120 of a notch, `dy` positive away from the person and `dx` positive to the right, at most 100,000 either way. |
| `key` | 4 | byte 1 `1` down or `0` up; bytes 2 and 3 the USB HID usage on the keyboard page (0x07), `u16`. |
| `heartbeat` | 5 | none. |

Keys travel as physical positions, so the controlled device's keyboard layout decides what a key types. A usage the controlled device has no key for is dropped there, and so are a key or button that goes up while up and a button that goes down while down. A key that goes down while down is the controlling device's key repeat, and the controlled device types it again as a repeat: it does not repeat on its own, so a stalled link cannot leave a key repeating.

## 6. Session order

A transfer session runs on one connection in this order:

```
Sender                                            Receiver
  TLS 1.3 handshake, both certificates  <------------>
  Discover                              ------------>
                                        <------------  DiscoverResponse
  Ask                                   ------------>
                                        <------------  AskResponse (accepted true or false)
  -- Data phase, only when accepted is true --
  FileStart (item 1)                    ------------>
  data frames for item 1                ------------>
  FileStart (item 2)                    ------------>
  data frames for item 2                ------------>
  ...
  Complete                              ------------>
                                        <------------  Ack (status ok or failed)
  both sides close
```

Rules:

- Data never starts before an accept. No `FileStart` may be sent until `AskResponse` with `accepted` `true` has been received (FR-9).
- The sender sends `FileStart` for each declared `file`, `text` and `image` item once, in the order the items were declared in Ask. `dir` and `url` items get no `FileStart`.
- For each item, the sender sends data frames whose lengths sum to exactly `size`. A frame is at most 1 MiB. This sender sends 64 KiB frames, except the last one of the item, which can be smaller. A receiver accepts any length up to the limit. Data is not compressed (FR-14).
- The receiver aborts on any of these: data for an item id absent from Ask; data for a `dir` or `url` item; a `FileStart` for a `dir` or `url` item; data beyond an item's declared size; a `FileStart` out of order or repeated; a full `text` item that is not valid UTF-8 or does not start with its `preview`; a full `image` item that fails the header check of section 5.4. The UTF-8 check runs on the whole item, because a frame can end inside a character.
- Data frames have no type, so a receiver inside an item reads whatever comes next as file bytes. A sender that stops short with no break is therefore not seen at its next control frame. Those bytes count as item data, and the transfer ends at the receiver's data limit (section 8) unless they happen to complete the item. This gives a sender no power it lacks, as it chooses the file bytes anyway.
- The sender MUST read incoming frames while it sends data, for example on a second thread. A `Cancel` from the receiver, or any control frame other than `Cancel` in the Data phase, stops the sender.
- `Cancel` may be sent by either side at any time (FR-13), in the form section 5.9 sets out.

Auto-accept: when the peer's fingerprint is pinned and its record has auto-accept on, the receiver skips the human decision and answers `accepted` `true` itself (FR-8). This is read from the record when the Ask arrives. Every check of the Ask still runs first, and only the prompt is skipped. An unpaired peer never skips it.

Allow-list rule: Ask is an allow-list. Only items declared in Ask may receive data, and only the declared size is accepted for each. Anything undeclared aborts the transfer (FR-10).

Acknowledgement rule: Ack is sent only after files are on disk. Section 7 sets out the order.

Session outcomes. These are local states, not wire messages:

| Event | Outcome |
|---|---|
| `AskResponse` with `accepted` `false` and reason `declined` | `declined` on both sides, no data sent |
| `AskResponse` with `accepted` `false` and any other reason | `failed` on both sides, with that reason, no data sent |
| No `AskResponse` within 60 seconds | `timed_out` |
| `Cancel` with reason `timeout` sent or received | `timed_out` |
| Any other `Cancel` sent or received | `cancelled` |
| Protocol error, connection loss, timeout, or `Ack` with status `failed` | `failed` |
| `Ack` with status `ok` | `done` |

The side whose 60 seconds run out first sends `Cancel` with reason `timeout`. The two timers run a moment apart, so without that row the other side would report `cancelled` for the same unanswered Ask.

A pairing exchange ends with pairing succeeded or pairing failed (section 5.10).

A control session runs `Discover`, `DiscoverResponse`, `ControlStart`, `ControlResponse`, then input data frames until one side ends it (section 5.11). It ends `cancelled` after a `Cancel`, `timed_out` after 5 s with no frame, and `failed` on a protocol error or a lost connection. It reports no transfer.

## 7. Receiver writes

For each file, the receiver writes its bytes to a hidden temp folder on the destination volume, with a random name inside the destination folder. It restores the file's `mtime` when one is declared, closes the file, then checks that its byte count equals the declared `size`. A file of 1 MiB or more is synced to the disk before that check. A smaller file is left to the operating system, and no folder is synced, so a power cut just after `Ack` can lose a file or leave it at its final name with missing data. The sender keeps its original. A rename keeps the time. `text` and `image` items are kept in memory, and `text`, `url` and `image` items are delivered as session events, never written as files (US-013).

After `Complete` is received and every declared item has its full data:

1. Move each top-level entry to the destination atomically, applying the conflict naming `name (2).ext` against what is on disk (US-009). A top-level entry is a file or a whole folder.
2. Restore the `mtime` of each `dir` item when it is declared.
3. Only after step 1 and step 2 succeed for every entry, send `Ack` with status `ok`.

Conflicts are judged per top-level name, and a transfer never enters a folder it did not create. An incoming `Photos` next to an existing `Photos` becomes `Photos (2)`, with no merge. Anything already at a name takes that name, including a dangling symlink, and a symlink or junction there is not followed.

If any step fails, the receiver sends `Ack` with status `failed` when it can, moves back whatever it moved, removes the temp folder, and leaves the destination unchanged (US-009, US-012).

A transfer that ends before `Complete` has moved nothing. Its report comes first and the temp folder goes straight after, because removing thousands of files can take longer than the 2 s a peer has to report a `Cancel`.

## 8. Timeouts

Values marked PRD come from the PRD. Values marked spec are chosen here, and US-005 onwards MUST use them.

| Where | Limit | Source | On expiry |
|---|---|---|---|
| TCP connect and TLS 1.3 handshake | 10 s | spec | `failed` |
| Receiver: the whole ClientHello after the accept, inside those 10 s | 2 s | spec | close |
| Receiver: `Discover` after the handshake | 5 s, 2 s from an unpaired peer | spec | close, nothing reported |
| `DiscoverResponse` after `Discover` | 5 s | spec | `failed` |
| Receiver: `Ask` or `PairStart` after `DiscoverResponse` | 30 s; 10 s from an unpaired peer in visible mode or while a code is on show; 2 s from any other unpaired peer | spec | close, nothing reported, as the sender may only have looked |
| `AskResponse` after `Ask`, for the human decision | 60 s | PRD (US-011) | `timed_out` on both sides, and the receiver closes its prompt |
| Receiver: no data frame during the Data phase | 30 s | spec | `failed` |
| Sender: each write during the Data phase, up to one TLS buffer | 30 s | spec | `failed` |
| `Ack` after `Complete` | 30 s plus 10 ms per declared item | spec | `failed` on the sender |
| Pairing exchange, each frame | 30 s | spec | pairing failed |
| Stop and report after a `Cancel`, on a link of at least 1 MiB/s | 2 s | PRD (US-012) | a requirement, not an expiry |
| Receiver: reads after its own `Cancel` during Data | 2 s | spec | close |
| Pairing code validity | 120 s | PRD (FR-5) | the code is invalid |
| Pairing attempts per code, counted at `PairStart` | 3 | PRD (FR-5) | the code is invalid |
| Visible mode | 10 minutes | PRD (FR-7) | the device returns to `vis` `p` |
| `ControlResponse` after `ControlStart` | 5 s | spec | `failed` |
| Controlled device: no frame during a control session | 5 s | spec | `Cancel` with reason `timeout`, everything held let go |
| Controlling device: each write during a control session | 5 s | spec | `failed` |
| Controlling device: heartbeat when nothing else went | 1 s | spec | a requirement, not an expiry |

Each read limit is a total deadline for its frame, not a limit per socket read, so a peer that sends one byte at a time cannot outlast it.

A receiver runs at most 8 handshakes at once (US-011). A further peer waits in the listen backlog, and its handshake limit starts when it is accepted. At most 4 of them come from one address, and a further connection from it is closed once accepted. A receiver also runs at most 16 exchanges at once past the handshake, and closes a further connection. Unpaired peers hold at most 8 of the 16, decided by the fingerprint TLS verified, so peers that anyone on the network can be never hold the places of paired ones. Neither limit is on the wire.

A `PairStart` from an unpaired peer that heard the placeholder name of section 5.3 gets `Cancel` with reason `error`, and counts no attempt, even when a code went on show after `Discover`.

## 9. Limits summary

| Limit | Value |
|---|---|
| Control frame body | 1,048,576 bytes for `Ask` from a peer that may ask, 4,096 bytes otherwise |
| Input data frame | 1 to 256 events of 12 bytes |
| Input `move` and `wheel` step | 100,000 either way |
| Data frame body | 1,048,576 bytes |
| `preview_jpeg` decoded | 65,536 bytes |
| `text` size | 1,048,576 bytes |
| `text` size, all items of one Ask | 4,194,304 bytes |
| `text` preview | 256 bytes |
| `image` size | 33 to 33,554,432 bytes |
| `image` width and height | 1 to 16,384 each, at most 33,554,432 pixels |
| `image` bytes held in memory, all receives at once | 67,108,864 bytes |
| `url` content | 2,048 bytes |
| Free-space margin | 67,108,864 bytes (64 MiB) |
| `name`, `model`, `sender_name` | 255 bytes |
| Item `path`, UTF-8 after NFC | 1,024 bytes |
| Item `id` | 32 bytes |
| `uuid` | 36 characters |

## 10. Deviations and open points

1. Text moved out of Ask on 2026-11-01. Inline text could not fit a 1 MiB Ask frame near its size limit, and it reached the receiver before an accept, against FR-9. Ask now carries a short `preview`, and the text follows in the Data phase.
2. US-007 added `name` and `os` to `PairStart` and set the pairing internals (section 5.10). Nothing had shipped, so the protocol version stays 1.
3. The device id and the TXT `id` derivation are set in section 1 and section 2. US-004 implements them as written. The TXT `id` was 32 hex characters in the first draft of this spec. US-004's acceptance criteria require 16, so the spec was corrected to 16 on 2026-11-01.
4. The 10 s, 5 s and 30 s timeouts are chosen here. They are starting values, and a later change needs a new spec version.
5. `Cancel` reason `version` is also used by `Discover`, so one code covers both version mismatches.
6. US-009 set the order in section 7: file times are restored before the move, and conflicts are judged per top-level entry. The wire format did not change.
7. US-011 added the `timed_out` row for `Cancel` with reason `timeout`, the outcome of a refusal other than `declined`, and the two receiver limits in section 8. The 16-exchange limit and the 30 s wait for the first request are chosen here. The wire format did not change.
8. US-012 added the break (section 3), because section 5.9 allowed `Cancel` at any time while a data frame has no type, so a `Cancel` inside an item was read as file bytes. `N = 0` was a protocol error before, so no valid data frame changes meaning. This changes the wire format, and nothing had shipped, so the protocol version stays 1. US-012 also added the receiver's reads after its own `Cancel`, and made a person's cancel end at `Complete`.
9. The batch 2 review (2026-11-02) added `< > " | ? *`, CONIN$, CONOUT$, and COM and LPT with 0, ¹, ², ³ to section 5.1, set the 255-unit rule for numbered names, reworded section 6 for an item that ends short with no break, made the pairing row in section 8 a limit per frame, and made the sender's write row a limit per write. It also added the 255-unit limit on a component. A Mac sender now refuses such names before Ask. The wire format did not change.
10. Three changes were made on 2026-11-02, because a sync per file delayed a `Cancel` and used up the `Ack` limit when many small files were in flight, and 1 MiB frames hid a `Cancel` on a slow link: only files of 1 MiB or more are synced (section 7), the sender sends 64 KiB frames (section 6), and the `Ack` limit grows with the item count (section 8). The wire format did not change, as a frame may still be up to 1 MiB.
11. On 2026-11-02 the 2 s `Cancel` target was limited to links of at least 1 MiB/s. A `Cancel` from the sender waits behind bytes already queued, so on a slower link it takes those bytes divided by the rate: 1.7 to 4.1 s at 0.5 MiB/s and 2.5 to 3.8 s at 0.25 MiB/s on loopback through a throttled relay. It still arrives, and both sides end `cancelled`. Meeting 2 s there would need flow control paced by the receiver.
12. US-013 tightened four rules on 2026-11-02. Nothing had shipped, so the protocol version stays 1. A text that does not start with its `preview` aborts the transfer (section 6). A `preview` longer than its `size` is refused as `invalid_ask` (section 5.4). A `url` needs a host and holds no whitespace or control character (section 5.4). An Ask of only `text` and `url` items skips the free-space check and creates no temp folder (section 5.5).
13. US-013 added three rules on 2026-11-03. Nothing had shipped, so the protocol version stays 1. A text of 256 bytes or less has an empty `preview`, because the preview would hold the whole text before the accept (section 5.4). This is a sender rule, and the frame format does not change. The `text` items of one Ask add up to at most 4,194,304 bytes, refused as `invalid_ask` on both sides (section 5.4). A `url` holds no Unicode format character (section 5.4). A text of 257 bytes or more still shows its first 256 bytes before the accept. Separately, the check for the host that item 12 requires now ends the authority at a backslash, as browsers do, so `http://\\` has no host.
14. `busy` was added to `AskResponse.reason` on 2026-11-03. A stalled app would otherwise hold every Ask and report in memory without end. A peer that may not ask still gets `not_allowed` first. Nothing had shipped, so the protocol version stays 1.
15. An item's path was limited to 1,024 bytes of UTF-8 after NFC on 2026-11-03 (section 5.1). Before, only a component had a limit. On Windows the long path form let one accepted Ask build about 16,000 nested folders and hold a session thread for minutes, while macOS stopped near its PATH_MAX of 1,024 bytes by accident. The sender refuses such a path before Ask and the receiver refuses the Ask with `invalid_ask`, through the one check both share. The wire format did not change, and nothing had shipped, so the protocol version stays 1. A macOS receiver may still fail to write a path near the limit after the accept, because PATH_MAX counts the destination folder too. That is expected to fail as a disk error, and has not been checked on a Mac.
16. A security review on 2026-11-03 found that a hidden receiver told its name and model to any peer that completed TLS (FR-3). Section 5.3 now gives a peer that is not paired, while visible mode is off and no pairing code is on show, the first 8 characters of the device id as `name` and `model`. Both fields keep their 1 to 255 byte rule, so a sender's checks pass. The wire format did not change, and nothing had shipped, so the protocol version stays 1.
17. The same review on 2026-11-03 found that 16 unpaired connections, each through `Discover` and then idle, held every exchange place, so a paired sender was closed after its handshake for as long as they stayed. Unpaired peers now hold at most 8 of the 16 places (section 8), wait 2 s instead of 5 s for `Discover`, and 10 s instead of 30 s for `Ask` or `PairStart`, or 2 s when the receiver is hidden and shows no code, since an Ask could then only be refused. The 10 s leaves a sender time to list a large folder, which it does between `DiscoverResponse` and `Ask`. Paired peers keep every limit they had. The wire format did not change.
18. The same review on 2026-11-03 found that any peer could make a receiver buffer a 1 MiB control frame before any trust check, which decoding turns into about 16 MiB of memory, and that a hidden receiver still parsed a 1 MiB `Ask` it could only refuse. A control frame is now at most 4,096 bytes where no `Ask` may come, and an `Ask` keeps 1,048,576 bytes only from a peer that may ask (section 3). Every message but `Ask` fits at its field limits, with every character escaped, so no valid frame changes meaning, and nothing had shipped, so the protocol version stays 1.
19. The same review on 2026-11-03 found that 8 silent TCP sockets held every handshake place for the full 10 s, so with the backlog behind them a paired sender's connect failed. A receiver now closes a connection whose whole ClientHello has not arrived 2 s after the accept, and runs at most 2 handshakes from one address (section 8). The 10 s total stays. A peer that sends its ClientHello and then stalls still holds a place for the 10 s, and one with many addresses can still fill all 8. The wire format did not change.
20. Item paths refuse Unicode format characters (category Cf) since 2026-11-03 (section 5.1), after a security review showed that `photo` U+202E `gpj.exe` passed the guard and showed as `photoexe.jpg` in Explorer and Finder. Unlike a `url`, where the same table applies, a name refuses U+200C and U+200D as well, which Persian text and emoji sequences use: a file name is not prose, and a hidden character makes two names that read the same. Such a file now fails at the sender before Ask, and a receiver refuses the Ask with `invalid_ask`, through the one check both share. The rule runs after NFC and after the 1,024-byte limit. The wire format did not change, and nothing had shipped, so the protocol version stays 1.
21. Control (section 5.11) was added on 2026-12-05: Ctrl+F1 on the PC hands its keyboard and mouse to a paired Mac, as input only, with no screen sharing. `DiscoverResponse` gains the optional `control`, which older devices never send and ignore, and two new messages run only after a sender saw `control` `true`, so an older device never receives them. The protocol version stays 1.
22. The `image` kind was added on 2026-12-05: a screenshot on one clipboard goes through Send Clipboard and lands on the other device's clipboard. `DiscoverResponse.media` gains the optional `image`, which older devices never send and ignore, and a sender sends an `image` item only to a device that said `image` `true`, so an older device never receives one. The protocol version stays 1.
23. Two receiver rules were added on 2026-12-25 after a security review, with no change to the wire format, so the protocol version stays 1. A device closes connections from addresses outside the local network before the TLS handshake (section 1), and drops an unpaired sender's `preview_jpeg` before any decoder sees it (section 5.4).
