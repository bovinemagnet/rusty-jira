#!/usr/bin/env bash
# Builds the app icons in this directory from the design master,
# docs/design/icons/app_icon_1.png (1254x1254, RGB, a rounded square on an opaque black
# background), with ImageMagick 7 (`magick`).
#
#   rusty-jira.png      1024x1024 RGBA, the rounded square at 824x824 with a 100-pixel margin
#   rusty-jira-256.png  256x256 RGBA, for the Linux hicolor theme
#   rusty-jira.ico      16, 24, 32, 48, 64 and 256 pixels, 32-bit, for the Windows executable
#
# usage: packaging/icons/build-icons.sh [<master.png>]
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
master="${1:-$here/../../docs/design/icons/app_icon_1.png}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The rounded square's edges in the master, measured to sub-pixel precision by scanning for the
# first non-black pixel: left 110.6, top 112.8, right 1135.5, bottom 1142.5; its corners fit
# circular arcs of radius 240 to 250. The mask is inset 3 pixels from those edges with a
# radius of 255, which keeps the anti-aliased black edge pixels of every corner at least a
# pixel outside it, so no black fringe survives. `roundrectangle` takes pixel centres (a
# continuous edge sits half a pixel further out) and corner radii.
magick -size 1254x1254 xc:black -fill white \
  -draw "roundrectangle 114.1,116.3 1131.9,1139.0 255,255" "$work/mask.png"

# The master with the mask as its alpha channel, trimmed to the rounded square, scaled to the
# 824-pixel body of the 1024-pixel grid (the square is 0.5% taller than wide; that is evened
# out) and centred with a 100-pixel transparent margin.
magick "$master" -alpha off "$work/mask.png" -alpha off -compose CopyOpacity -composite -compose Over \
  -background none -trim +repage \
  -resize '824x824!' -gravity center -extent 1024x1024 \
  -strip "PNG32:$here/rusty-jira.png"

magick "$here/rusty-jira.png" -resize 256x256 -strip "PNG32:$here/rusty-jira-256.png"

# Each size is resized from the 1024-pixel icon and stored as a 32-bit bitmap with alpha.
magick "$here/rusty-jira.png" -define icon:auto-resize=256,64,48,32,24,16 "$here/rusty-jira.ico"
