#!/bin/sh
# Draws the banner of the README in both themes. Needs agent-browser, and the two fonts (see README.md).
set -eu
cd "$(dirname "$0")"

export AGENT_BROWSER_SESSION="pitu-banner-$$"
agent-browser --allow-file-access set viewport 1280 640 2
trap 'agent-browser close >/dev/null' EXIT

for theme in dark light; do
    agent-browser open "file://$PWD/banner.html?theme=$theme"
    agent-browser wait --fn 'document.fonts.size === 2 &&
        Array.from(document.fonts).every(font => font.status === "loaded") &&
        Array.from(document.images).every(image => image.complete && image.naturalWidth > 0)'
    agent-browser screenshot "$PWD/pitu-banner-$theme.png"
done
