#!/bin/sh
# Renders nodem-client.svg into the icons the program embeds (needs inkscape and ImageMagick):
#   icon-128.rgba      raw 128x128 RGBA, the window icon (src/display.rs)
#   nodem-client.ico   16-256 px, the icon of the Windows executable (build.rs)
#   nodem-client.png   256x256, for desktop entries and packaging
# The logo has a transparent background and is wider than high: it is centered on a transparent
# square, and the alpha channel is kept.
set -e
cd "$(dirname "$0")"
square() { # size
    inkscape nodem-client.svg -o /tmp/nodem-logo-$1.png -w $(($1 * 7 / 8)) >/dev/null 2>&1
    convert /tmp/nodem-logo-$1.png -background none -gravity center -extent $1x$1 "$2"
}
square 256 nodem-client.png
convert nodem-client.png -resize 128x128 -depth 8 rgba:icon-128.rgba
for s in 16 32 48; do convert nodem-client.png -resize ${s}x${s} -background none /tmp/nodem-icon-$s.png; done
convert /tmp/nodem-icon-16.png /tmp/nodem-icon-32.png /tmp/nodem-icon-48.png nodem-client.png nodem-client.ico
