#!/usr/bin/env bash
set -euo pipefail

capture_session() {
    local launcher=/usr/libexec/at-spi-bus-launcher
    if [[ ! -x "$launcher" ]]; then
        launcher=/usr/lib/at-spi2-core/at-spi-bus-launcher
    fi
    "$launcher" --launch-immediately &
    launcher_pid=$!
    trap 'kill "$launcher_pid" "${registry_pid:-}" "${appearance_pid:-}" 2>/dev/null || true' EXIT
    local bus=(gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus --timeout 5)
    local address="" attempt
    for attempt in {1..20}; do
        if address=$("${bus[@]}" --method org.a11y.Bus.GetAddress 2>/dev/null); then
            break
        fi
        sleep 0.25
    done
    if [[ -z "$address" ]]; then
        echo "AT-SPI did not register on the session bus" >&2
        return 1
    fi
    export AT_SPI_BUS_ADDRESS
    AT_SPI_BUS_ADDRESS=$(cut -d "'" -f2 <<<"$address")
    "${bus[@]}" --method org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled '<true>'
    "$(dirname "$launcher")/at-spi2-registryd" &
    registry_pid=$!
    /usr/bin/python3 "$1" &
    appearance_pid=$!
    gdbus wait --session --timeout 8 org.freedesktop.portal.Desktop
    shift
    /usr/bin/python3 "$@"
}

if [[ ${1:-} == --capture ]]; then
    shift
    capture_session "$@"
    exit
fi

app_dir=$(realpath "${1:?Supply the extracted Linux package directory}")
tag=${2:?Supply the release tag}
output=$(realpath -m "${3:?Supply the output directory}")
project=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tools="$project/.github/scripts/gallery"
scratch=$(mktemp -d)
cleanup() {
    local status=$?
    if (( status != 0 )) && [[ -f "$scratch/captures/desktop.log" ]]; then
        tail -n 40 "$scratch/captures/desktop.log" >&2
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT

export XDG_CONFIG_HOME="$scratch/config" XDG_DATA_HOME="$scratch/data"
export XDG_CACHE_HOME="$scratch/cache" XDG_RUNTIME_DIR="$scratch/runtime"
mkdir -m 700 "$XDG_RUNTIME_DIR"
export LC_ALL=C.UTF-8 PYTHONDONTWRITEBYTECODE=1
unset WAYLAND_DISPLAY

/usr/bin/python3 "$tools/demo.py" "$scratch/demo"
"$app_dir/assetcraft-cli" create "$scratch/library.sqlite" "Orbital collection"
"$app_dir/assetcraft-cli" add "$scratch/library.sqlite" "$scratch/demo/"*

xvfb-run -a -s '-screen 0 1440x960x24 -nolisten tcp' dbus-run-session -- \
    bash "$tools/session.sh" --capture \
    "$tools/appearance.py" "$tools/capture.py" "$app_dir/assetcraft-desktop" "$scratch/demo" "$scratch/library.sqlite" "$scratch/captures"

/usr/bin/python3 "$tools/compose.py" "$tag" "$project/assets/icon.png" "$scratch/captures" "$output"
