/*
 * The C boundary of the Osprey core. Hand-written, and kept in step with
 * crates/osprey-ffi/src/lib.rs by a test.
 *
 * Calls return OSPREY_OK or an OSPREY_ERR_ code. Everything that takes time runs on threads inside
 * the core and reports through the event callback, so no call here waits on the network. The
 * exceptions are osprey_start, which runs the secret callbacks, and osprey_stop.
 *
 * Text is NUL-terminated UTF-8. The core does not keep any pointer passed to a call.
 *
 * Every call except osprey_stop can be made from any thread, at the same time as others, and from
 * inside the event callback. osprey_stop must be the last call on a context, with no other call on
 * it still running.
 *
 * A panic in Rust does not cross this boundary. In debug builds a call that panics returns
 * OSPREY_ERR_INTERNAL. Release builds use panic = "abort", so a panic ends the process there.
 */

#ifndef OSPREY_H
#define OSPREY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define OSPREY_OK 0
/* A null pointer, text that is not UTF-8, malformed JSON, or a value that breaks a rule. */
#define OSPREY_ERR_ARGUMENT 1
/* No transfer has this id: it ended, or the Ask was already answered. */
#define OSPREY_ERR_UNKNOWN_ID 2
/* The identity could not be read or saved through the secret callbacks. */
#define OSPREY_ERR_SECRET 3
/* The data folder failed, or the address cannot be bound. */
#define OSPREY_ERR_START 4
/* The context is stopping. Seen only by a call from the event callback during osprey_stop. */
#define OSPREY_ERR_STOPPING 5
/* osprey_stop was called from inside the event callback, which it would wait for. Nothing stopped. */
#define OSPREY_ERR_IN_CALLBACK 6
/* A bug or a system failure in the core. */
#define OSPREY_ERR_INTERNAL 7
/* osprey_send: a text is over 1 MiB, or the texts together are over 4 MiB. Nothing was sent. */
#define OSPREY_ERR_TEXT_TOO_LARGE 8
/* The list of paired devices could not be read or saved. */
#define OSPREY_ERR_STORE 9
/* osprey_list_peers: `*out_length` says how much the text needs, without its NUL.
 * osprey_take_image: `*out_length` says how many bytes the image has. */
#define OSPREY_ERR_BUFFER_TOO_SMALL 10

/* OspreyInput.kind. */
#define OSPREY_INPUT_MOVE 1
#define OSPREY_INPUT_BUTTON 2
#define OSPREY_INPUT_WHEEL 3
#define OSPREY_INPUT_KEY 4

/* What osprey_secret_get_fn returns. Anything else is a failure. */
#define OSPREY_SECRET_FOUND 0
#define OSPREY_SECRET_MISSING 1
/* The largest secret. Secrets are the identity key and certificate, well under this. */
#define OSPREY_SECRET_MAX 4096

/* Six digits and a NUL. */
#define OSPREY_CODE_SIZE 7
/* 64 hex digits and a NUL. */
#define OSPREY_DEVICE_ID_SIZE 65
/* 16 hex digits and a NUL. */
#define OSPREY_ADVERTISED_ID_SIZE 17

typedef struct OspreyContext OspreyContext;

/*
 * One event, as a JSON object with its name in "event". `json` is valid only during the call.
 *
 * Events arrive one at a time and in order, on one thread of the core, so keep this short: a
 * slow callback delays later events, though not the transfers, until about 8 MiB of events is
 * waiting: then a new Ask is refused as "busy" and progress is dropped, but every id that an
 * ask or auto_accepted event gave still gets its ended event. The first event can arrive
 * before osprey_start returns, and a transfer's events before osprey_send returns.
 *
 * Events:
 *
 *   ask             Answer with osprey_respond_to_ask within 60 s.
 *                   id, transfer_id, device_id, sender_name, trust ("paired", "unpaired"),
 *                   items, total_size, preview_jpeg (optional). For a paired sender that
 *                   osprey_set_peer_name named, sender_name is that name. Each item has id, kind ("file",
 *                   "dir", "text", "url", "image") and path, size, content, preview, mtime as
 *                   docs/protocol.md section 5.4 gives them. A text of 256 bytes or less has
 *                   an empty preview, so show its kind and size. An image is
 *                   the only item of its Ask, and shows its preview_jpeg.
 *   auto_accepted   As ask, from a paired device with auto-accept on. Nobody is asked.
 *   progress        id, bytes_done, bytes_total, current_name (optional), seconds_left
 *                   (optional). At most ten a second, in both directions, with the same
 *                   fields. When receiving, id is the one the ask or auto_accepted event gave,
 *                   it comes only after the accept and only once data flows, bytes_total is
 *                   the Ask's total_size and current_name the last part of the file's path.
 *                   current_name is left out while a text or an image is the
 *                   item. A received
 *                   current_name is peer text, as the sender chose it.
 *   ended           Always the last event of a transfer.
 *                   id, direction ("send", "receive"), state ("done", "declined", "timed_out",
 *                   "cancelled", "failed"), reason (optional code for the UI's strings),
 *                   detail (optional English text for a log), device_id (optional),
 *                   transfer_id (optional), files (final paths), texts, urls, image
 *                   (optional, only when an image arrived: its size in bytes; take the bytes
 *                   with osprey_take_image during this call).
 *                   An id that no ask introduced is an Ask refused before anyone was asked.
 *   paired          id (only where the code was typed), device_id, name, os, auto_accept.
 *   pair_failed     id (only where the code was typed), reason, detail. Where the code is on
 *                   show, any peer on the network can cause this by trying a code.
 *   looked_up       id, device_id, name, model, os, trust ("paired", "unpaired"), heif,
 *                   accepting, control (the peer would take a control session from this
 *                   device now). The answer to osprey_look_up. trust is this device's own record
 *                   of the peer, never what the peer claimed. For a paired peer that
 *                   osprey_set_peer_name named, name is that name.
 *   look_up_failed  id, reason, detail.
 *   control_started id, direction, device_id. On a Mac, direction is "controlled": a paired
 *                   device that osprey_set_allow_control allows took control of this device's
 *                   keyboard and mouse. Its input goes to the osprey_set_input function, never
 *                   through events. osprey_cancel(id) ends it.
 *   control_ended   Always the last event of a control session, in either direction.
 *                   id, direction ("controlled", "controlling"), state ("cancelled",
 *                   "timed_out", "failed"), reason (optional, spelled as in ended),
 *                   detail (optional), device_id (optional). On the controlled side every key
 *                   and button still down came up through the input function before this.
 *
 * reason in ended: "user", "timeout", "error", "version" when cancelled. When failed:
 * "connection", "tls", "protocol", "not_accepting", "no_images" (the peer takes no image; it may
 * need updating), "insufficient_storage", "not_allowed",
 * "invalid_ask", "busy", "ask_too_large", "send", "receive", "store", "ack_failed", "internal".
 *
 * reason in pair_failed: "invalid_code", "code_expired", "code_invalidated", "refused",
 * "confirmation_failed", "cancelled", "protocol", "connection", "store", "internal".
 *
 * reason in look_up_failed: "connection", "tls", "protocol", "identity", "version", "cancelled",
 * "internal".
 *
 * Event text comes from the peer, so treat it as untrusted, and do not log ask or ended events.
 */
typedef void (*osprey_event_fn)(const char *json, void *user_data);

/*
 * Reads the secret saved under `name` into `buffer`, which holds `capacity` bytes, and sets
 * `*out_length`. Returns OSPREY_SECRET_FOUND, OSPREY_SECRET_MISSING, or anything else on a failure.
 */
typedef int32_t (*osprey_secret_get_fn)(const char *name, uint8_t *buffer, size_t capacity,
                                     size_t *out_length, void *user_data);

/* Saves the secret under `name`, replacing any other. Returns 0, or anything else on a failure. */
typedef int32_t (*osprey_secret_set_fn)(const char *name, const uint8_t *value, size_t length,
                                     void *user_data);

/*
 * The secret functions run on the thread of osprey_start and only during it. The store behind
 * them must protect the values, so not a plain file. The event function runs on another
 * thread, so `user_data` must be safe to use from there.
 */
typedef struct OspreyCallbacks {
    osprey_event_fn on_event;
    osprey_secret_get_fn secret_get;
    osprey_secret_set_fn secret_set;
    void *user_data;
} OspreyCallbacks;

typedef struct OspreyInfo {
    /* The listening port, for the DNS-SD record. */
    uint16_t port;
    /* This device's id, which a peer pins. */
    char device_id[OSPREY_DEVICE_ID_SIZE];
    /* The "id" TXT value of the DNS-SD record. */
    char advertised_id[OSPREY_ADVERTISED_ID_SIZE];
} OspreyInfo;

/*
 * Starts listening. `config_json`:
 *
 *   name          1 to 255 bytes, shown to peers.
 *   model         1 to 255 bytes, shown to peers.
 *   data_dir      Holds the peer list. Created if missing.
 *   destination   The folder received files go to. osprey_set_destination changes it.
 *   heif          Optional bool. True when this device can read HEIF.
 *   image         Optional bool. True when the app puts a received image on the clipboard, so
 *                 peers may send one. Without it, an Ask with an image is refused.
 *   listen        Optional "address:port". Default "0.0.0.0:0", any address and a free port.
 *
 * Unknown fields are refused. Sets `*out_context`, and `*out_info` if it is not null.
 */
int32_t osprey_start(const char *config_json, const OspreyCallbacks *callbacks, OspreyInfo *out_info,
                  OspreyContext **out_context);

/*
 * Stops listening, cancels every transfer, waits up to 3 s for them to report, delivers the
 * events still queued, and frees the context. No event arrives after this returns. A transfer
 * blocked on a stalled peer can outlast the wait: its thread ends at its own limit, without an
 * event. Waits for a running event callback. From inside one it returns OSPREY_ERR_IN_CALLBACK
 * and the context stays valid.
 */
int32_t osprey_stop(OspreyContext *context);

/*
 * Turns the 10-minute visible mode on or off. It ends by itself after 10 minutes, without an
 * event, so the app keeps its own timer for the switch and the DNS-SD record.
 */
int32_t osprey_set_visible(OspreyContext *context, bool visible);

/*
 * Sends, and sets `*out_id` for osprey_cancel and the events. `request_json`:
 *
 *   host          A name or an address, with a zone if it needs one.
 *   port          The peer's port.
 *   device_id     Optional. The peer's full device id. With it, only that device is accepted.
 *   paths         Optional list of files and folders.
 *   texts         Optional list of texts, up to 1 MiB each and 4 MiB together.
 *   urls          Optional list of http and https links.
 *   preview_jpeg  Optional base64 JPEG thumbnail, up to 64 KiB once decoded.
 *   image         Optional base64 PNG from the clipboard, up to 32 MiB once decoded, with a
 *                 header docs/protocol.md section 5.4 allows. It goes on its own: with paths,
 *                 texts or urls, or when it is no such PNG, this returns OSPREY_ERR_ARGUMENT.
 *                 A peer that takes no image ends the send as "no_images".
 *
 * At least one of paths, texts, urls or image must hold something. Texts over their limits return
 * OSPREY_ERR_TEXT_TOO_LARGE here, before any connection, and an empty text or a url the protocol
 * refuses returns OSPREY_ERR_ARGUMENT. Anything that fails after this returns arrives as an ended
 * event, such as "ask_too_large" for items that do not fit one frame together.
 */
int32_t osprey_send(OspreyContext *context, const char *request_json, uint64_t *out_id);

/* Answers an ask event. Works once per Ask. */
int32_t osprey_respond_to_ask(OspreyContext *context, uint64_t id, bool accept);

/*
 * Stops a transfer in either direction, or an osprey_pair. The ending arrives as an event. A
 * transfer past its last byte can still end "done". While the connection is being made, the
 * ending waits for that to finish, up to about 10 s per address.
 */
int32_t osprey_cancel(OspreyContext *context, uint64_t id);

/*
 * Asks a device found through DNS-SD who it is, without a word to its user, and sets `*out_id`
 * for osprey_cancel. The result arrives as a looked_up or look_up_failed event. `request_json`:
 *
 *   host           A name or an address, with a zone if it needs one.
 *   port           The peer's port.
 *   advertised_id  The TXT "id" of the record. A certificate that does not match it ends as
 *                  "identity", because a DNS-SD record proves nothing.
 */
int32_t osprey_look_up(OspreyContext *context, const char *request_json, uint64_t *out_id);

/*
 * Pairs with a device showing a code, and sets `*out_id` for osprey_cancel. The result arrives as
 * a paired or pair_failed event. `request_json`:
 *
 *   host       A name or an address, with a zone if it needs one.
 *   port       The peer's port.
 *   code       The digits, as text.
 *   device_id  Optional. The peer's full device id. With it, only that device is accepted, and
 *              any other ends as "connection".
 */
int32_t osprey_pair(OspreyContext *context, const char *request_json, uint64_t *out_id);

/*
 * Issues a new code to show, replacing any other, and writes it to `out_code`. Peers can use it
 * for 2 minutes, for 3 attempts, or until it pairs or osprey_pair_hide_code runs.
 */
int32_t osprey_pair_show_code(OspreyContext *context, char out_code[OSPREY_CODE_SIZE]);

/* Withdraws the code on show, if any. */
int32_t osprey_pair_hide_code(OspreyContext *context);

/*
 * Writes the paired devices to `buffer` as a NUL-terminated JSON array, ordered by device id, and
 * sets `*out_length` to the length of that text without its NUL. Each entry has device_id, name,
 * os ("macos", "windows"), auto_accept, allow_control, and custom_name when osprey_set_peer_name
 * gave one. name is peer text, the name the device sent when it paired. If `capacity` is too small this
 * returns OSPREY_ERR_BUFFER_TOO_SMALL with `*out_length` set, and `buffer` can be null at capacity 0.
 */
int32_t osprey_list_peers(OspreyContext *context, char *buffer, size_t capacity, size_t *out_length);

/*
 * Copies the image of the ended event the callback is handling into `buffer`, which holds
 * `capacity` bytes, and sets `*out_length` to its size. Call it from inside that callback, or
 * from a thread the callback waits on, with the event's id: once the callback returns, the
 * bytes are gone, taken or not, and this returns OSPREY_ERR_UNKNOWN_ID. The ended event's image
 * field gives the size, so one call with that much room takes it. A smaller buffer returns
 * OSPREY_ERR_BUFFER_TOO_SMALL and keeps the bytes for another try; `buffer` can be null at
 * capacity 0. The bytes passed docs/protocol.md section 5.4's header check and were never
 * decoded: decode them only with the system's PNG decoder.
 */
int32_t osprey_take_image(OspreyContext *context, uint64_t id, uint8_t *buffer, size_t capacity,
                       size_t *out_length);

/*
 * Removes a pairing, so that device counts as a stranger from its next Ask on. Its own record of
 * this device stays. Removing a device that is not paired returns OSPREY_OK.
 */
int32_t osprey_forget_peer(OspreyContext *context, const char *device_id);

/*
 * Turns auto-accept on or off for a paired device. It holds from that device's next Ask on, and
 * OSPREY_ERR_UNKNOWN_ID says it is not paired.
 */
int32_t osprey_set_auto_accept(OspreyContext *context, const char *device_id, bool on);

/*
 * Names a paired device on this device only, in place of the name it sends, or with a null `name`
 * or one of only spaces gives it its own name back. From then on its looked_up and its Asks carry
 * the name, and osprey_list_peers has it as custom_name; the device itself never hears it. A new
 * pairing starts without one. OSPREY_ERR_ARGUMENT refuses a name with a control character, nothing
 * that draws, or more than 255 bytes after trimming; OSPREY_ERR_UNKNOWN_ID says it is not paired.
 */
int32_t osprey_set_peer_name(OspreyContext *context, const char *device_id, const char *name);

/* Sets the folder for Asks from now on. An Ask already made keeps the folder it started with. */
int32_t osprey_set_destination(OspreyContext *context, const char *path);

/*
 * One input event of a control session (docs/protocol.md section 5.11). `kind` is one of
 * OSPREY_INPUT_*, and only its fields mean anything:
 *
 *   OSPREY_INPUT_MOVE    dx, dy: the pointer's step in the controlling device's pixels.
 *   OSPREY_INPUT_BUTTON  button (0 left, 1 right, 2 middle, 3 back, 4 forward), down.
 *   OSPREY_INPUT_WHEEL   dx, dy in 1/120 of a notch; dy positive scrolls away from the person,
 *                     dx positive to the right.
 *   OSPREY_INPUT_KEY     usage (USB HID keyboard page), down. osprey_mac_key_code maps it.
 *
 * Nothing goes up while up, and a button never goes down twice. A key down for a key already
 * down is the controlling device's key repeat: post it as a repeat.
 */
typedef struct OspreyInput {
    uint8_t kind;
    uint8_t button;
    bool down;
    uint16_t usage;
    int32_t dx;
    int32_t dy;
} OspreyInput;

/*
 * Takes each input event of control session `id` on that session's thread, in order, so post it
 * and return: the next event waits. `input` is valid only during the call.
 */
typedef void (*osprey_input_fn)(uint64_t id, const OspreyInput *input, void *user_data);

/*
 * Sets where control input goes, or with a null `on_input` takes it away, after which nobody can
 * start a control session. `user_data` must be safe to use from any thread and stay valid until
 * osprey_stop returns, because a call under way can finish after this returns.
 */
int32_t osprey_set_input(OspreyContext *context, osprey_input_fn on_input, void *user_data);

/*
 * Says whether this device can be controlled now: on macOS, while Accessibility lets the app post
 * events. Off at start. Turning it off ends no running session; osprey_cancel does.
 */
int32_t osprey_set_controllable(OspreyContext *context, bool on);

/*
 * Lets a paired device control this one's keyboard and mouse, or stops letting it. Off for every
 * device until turned on. It holds from that device's next connection on, and
 * OSPREY_ERR_UNKNOWN_ID says it is not paired.
 */
int32_t osprey_set_allow_control(OspreyContext *context, const char *device_id, bool on);

/*
 * Sets `*out_code` to the macOS virtual key code (kVK_*) for a HID usage. `iso` is true on an
 * ISO keyboard (KBGetLayoutType(LMGetKbdType()) == kKeyboardISO), which swaps the key left of 1
 * and the key right of left Shift. OSPREY_ERR_UNKNOWN_ID when a Mac has no such key.
 */
int32_t osprey_mac_key_code(uint16_t usage, bool iso, uint16_t *out_code);

#ifdef __cplusplus
}
#endif

#endif
