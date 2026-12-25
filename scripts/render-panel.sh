#!/bin/sh
# Render one Windows panel state to PNG from the shared osprey-ui display list.
#
#   scripts/render-panel.sh <state> <light|dark> [--lang tr|en] [--scale N] [--out PATH]
#       [--hover ID] [--pressed ID] [--focus ID] [--motion reduce] [--accent RRGGBB]
#
# IDs are control names such as settings, device-1 (the sample device's key), add-device, choose-file, send-clipboard,
# visibility, decline, accept, cancel, close, open-folder, retry, open-link, back, change-folder,
# code-entry, auto-accept-1, rename-1, name-entry-1 and remove-1 (the first sample paired device's key), network-settings,
# allow-firewall, later and open-at-login.
# States: idle, idle-hot, incoming, waiting, converting, transfer, sent, received, failed, pair,
# idle-five (five devices, no scroll), idle-many (eight devices, scrolled, with the cue),
# sending (a send in progress), declined (a send the other device declined), incoming-text
# (an Ask of a short text: kind, size and the warning), incoming-link, receiving (a receive
# running), received-text (text copied), received-link (a link with Open), and pairing and the
# settings view under macOS's --render-state names: pair-code (a code for anyone, titled Add new
# device), pair-nearby (with visible devices to type for), pair-entry, pair-entry-partial,
# pair-entry-failed, pair-working, pair-done, pair-failed, settings, settings-empty and
# settings-failed, then the Windows network states: empty (no device found), network-public (a
# Public network, nothing found), network-firewall (the firewall keeps a found device out) and
# firewall (the first run's explanation of the firewall prompt), and pair-nearby-many (a code
# with nine nearby devices, whose rows scroll, with the cue), receiving-progress, and settings-rename
# (the first paired device's name being typed).
# Writes target/render-panel/<state>-<theme>[-en].png at scale 2 by default and prints the path.
# Text is Turkish by default, like docs/ui-sketch.html. This checks layout and states, not
# Direct2D output: Segoe UI is not on this Mac, so text uses Helvetica Neue.
set -eu

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

if [ $# -lt 2 ]; then
  echo "usage: scripts/render-panel.sh <state> <light|dark> [--lang tr|en] [--scale N] [--out PATH]" >&2
  exit 2
fi

cargo run --quiet -p render-panel -- "$@"
