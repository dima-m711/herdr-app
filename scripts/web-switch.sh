#!/bin/bash
# Which Herdr window app runs on the real home: the official Herdr.app or Herdr Web.app.
# Both use ~/.config/herdr-app and the installed herdr-core, so nothing moves between them;
# terminals and agents live in herdr-core and keep running while the window app changes.
# Only one may run at a time: each takes ~/.config/herdr-app/herdr-app.sock.
#
#   scripts/web-switch.sh status     which app runs, the core, native_views, harc-web
#   scripts/web-switch.sh preflight  check both bundles, change nothing
#   scripts/web-switch.sh web        quit Herdr.app, open Herdr Web.app
#   scripts/web-switch.sh official   quit Herdr Web.app, open Herdr.app (the rollback)
set -euo pipefail
official=$HOME/Applications/Herdr.app
web="$HOME/Applications/Herdr Web.app"

running() { pgrep -f "^$1/Contents/MacOS/$2\$" >/dev/null; }
official_up() { running "$official" Herdr; }
web_up() { running "$web" "Herdr Web"; }

status() {
  if official_up; then echo "running: Herdr.app (official)"; fi
  if web_up; then echo "running: Herdr Web.app"; fi
  official_up || web_up || echo "running: no Herdr window app"
  echo "core: $(hc --version)"
  echo "settings: native_views=$(jq -r '.native_views // "unset"' "$HOME/.config/herdr-app/settings.json")"
  echo "harc-web: $([[ -f $HOME/.config/herdr-app/mods/harc-web/mod.json ]] && echo installed || echo absent)"
}

quit() {
  local id=$1 check=$2
  $check || return 0
  osascript -e "tell application id \"$id\" to quit"
  for _ in $(seq 1 40); do $check || return 0; sleep 0.5; done
  echo "web-switch: $id did not quit; quit it yourself (⌘Q) and run this again" >&2
  exit 1
}

opened() {
  local check=$1
  for _ in $(seq 1 40); do
    if $check && herdr-app status >/dev/null 2>&1; then herdr-app status | jq -c '{errors}'; status; return 0; fi
    sleep 0.5
  done
  echo "web-switch: the app did not answer herdr-app status within 20 s" >&2
  exit 1
}

preflight() {
  [[ -d $official ]] || { echo "preflight: $official is missing" >&2; exit 1; }
  "$(dirname "$0")/web-build-app.sh" --verify
  [[ $(readlink "$HOME/.local/bin/herdr-app") == "$official/Contents/MacOS/Herdr" ]] || echo "preflight: note: the herdr-app CLI link is not the official app's"
  status
}

case ${1:-status} in
  status) status ;;
  preflight) preflight ;;
  web) preflight >/dev/null; quit dev.herdr.app official_up; open -b dev.herdr.app.web; opened web_up ;;
  official) quit dev.herdr.app.web web_up; open -b dev.herdr.app; opened official_up ;;
  *) echo "usage: scripts/web-switch.sh status|preflight|web|official" >&2; exit 2 ;;
esac
