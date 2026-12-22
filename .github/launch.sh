#!/usr/bin/env bash
# Opens a file in the real app, takes a picture of the whole screen, and fails
# if the app stops by itself. Meant for the build servers.
#
# Usage: launch.sh APP FILE SCREENSHOT
set -euo pipefail

"$1" "$2" &
app=$!
trap 'kill "$app" 2>/dev/null || true' EXIT

sleep 10
if ! kill -0 "$app" 2>/dev/null; then
    status=0
    wait "$app" || status=$?
    echo "The app stopped by itself, with status $status" >&2
    exit 1
fi

# The picture is only there to look at, so failing to take it is fine.
case "$RUNNER_OS" in
Linux) import -window root "$3" ;;
macOS) screencapture -x "$3" ;;
Windows)
    SCREENSHOT=$3 pwsh -NoProfile -Command '
        Add-Type -AssemblyName System.Windows.Forms, System.Drawing
        $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
        [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
        $image.Save("$PWD/$env:SCREENSHOT")'
    ;;
esac || echo "No picture could be taken" >&2
echo "The app is still running after 10 seconds"
