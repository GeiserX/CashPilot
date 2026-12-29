#!/usr/bin/env bash
# Read a picture of the window: it shows the first page of a new folder, with the style. The
# page is drawn only after an answer of Rust.
#
#   packaging/desktop/linux/page.sh PICTURE.png
#
# A window without its page is empty. Without its style sheet most of it is white.
set -euo pipefail
picture=$(realpath "${1:?pass a picture of the window}")
styles="$(dirname "${BASH_SOURCE[0]}")/../../../apps/desktop/frontend/src/style.css"
wanted=$(sed -nE 's/^ *--bg-primary: *#([0-9a-f]{6});.*/\1/p' "$styles")
[ -n "$wanted" ] || { echo "the style sheet names no background" >&2; exit 1; }
large=$(mktemp --suffix .png)
trap 'rm -f -- "$large"' EXIT

# Dark on light and twice as large: Tesseract 4 of Ubuntu 22.04 reads nothing else.
ffmpeg -nostdin -loglevel error -y -i "$picture" -vf negate,scale=iw*2:-1:flags=lanczos "$large"
text=$(tesseract "$large" stdout 2> /dev/null | tr -s '[:space:]' ' ')
# Without blanks on both sides: Tesseract 4 also puts one into the middle of a word. Without the
# name: Tesseract 5 of Debian 13 reads "CashPilptClub" in a heading that is drawn correctly.
for words in 'Welcome to' 'Get started'; do
	grep -qiF "${words// /}" <<< "${text// /}" || { echo "the window does not show \"$words\". It shows: ${text:0:600}" >&2; exit 1; }
done

# The colour that most of the window has, out of 60 by 40 points.
most=$(ffmpeg -nostdin -loglevel error -i "$picture" -vf scale=60:40:flags=neighbor,format=rgb24 -frames:v 1 -f rawvideo - |
	od -An -v -tx1 -w3 | tr -d ' ' | sort | uniq -c | sort -rn | awk 'NR == 1 { print $2 }')
[ "$most" = "$wanted" ] || { echo "most of the window has the colour $most, not $wanted" >&2; exit 1; }
echo "the first page with an answer of Rust, colour $most"
