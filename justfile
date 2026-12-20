default_port := "8000"
default_dir := "uploads"

# List available recipes
default:
    @just --list

# Compile the lan-drop binary
build:
    rustc -O lan_drop.rs -o lan-drop

# Start lan-drop normally (local Wi-Fi only)
start port=default_port dir=default_dir: build
    ./lan-drop "{{port}}" "{{dir}}"

# Enable Tailscale Funnel, start lan-drop, and stop Funnel on exit
tailscale port=default_port dir=default_dir: build
    #!/usr/bin/env sh
    set -eu
    cleaned=0
    cleanup() {
        if [ "$cleaned" -eq 0 ]; then
            cleaned=1
            echo ""
            echo "Stopping Tailscale Funnel..."
            tailscale funnel --https=443 off >/dev/null 2>&1 || true
        fi
    }
    trap cleanup EXIT
    trap 'cleanup; exit 0' INT TERM
    tailscale funnel --bg "{{port}}"
    status=0
    ./lan-drop "{{port}}" "{{dir}}" || status=$?
    if [ "$status" -eq 130 ] || [ "$status" -eq 143 ]; then
        exit 0
    fi
    exit "$status"

# Turn on Tailscale Funnel in the background
funnel-on port=default_port:
    tailscale funnel --bg "{{port}}"

# Turn off Tailscale Funnel (safe if already off)
funnel-off:
    #!/usr/bin/env sh
    set -eu
    if out=$(tailscale funnel --https=443 off 2>&1); then
        echo "Tailscale Funnel stopped."
    elif echo "$out" | grep -q "handler does not exist"; then
        echo "Tailscale Funnel is already off."
    else
        echo "$out" >&2
        exit 1
    fi

# Show current Tailscale Funnel status
funnel-status:
    tailscale funnel status
