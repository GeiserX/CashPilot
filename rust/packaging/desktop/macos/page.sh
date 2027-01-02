#!/usr/bin/env bash
# Read a picture of the window: it shows the first page of a new folder, with the style. The
# page is drawn only after an answer of Rust.
#
#   packaging/desktop/macos/page.sh PICTURE.png
#
# A window without its page is empty. Without its style sheet the logo fills the window, and
# the text is below it.
set -euo pipefail
picture=$(realpath "${1:?pass a picture of the window}")
styles="$(dirname "${BASH_SOURCE[0]}")/../../../apps/desktop/frontend/src/style.css"
wanted=$(sed -nE 's/^ *--bg-primary: *#([0-9a-f]{6});.*/\1/p' "$styles")
[ -n "$wanted" ] || { echo "the style sheet names no background" >&2; exit 1; }
osascript -l JavaScript - "$picture" "$wanted" <<'JS'
ObjC.import('AppKit')
ObjC.import('Vision')
function run([picture, wanted]) {
	const url = $.NSURL.fileURLWithPath(picture)
	const file = $.NSBitmapImageRep.imageRepWithData($.NSData.dataWithContentsOfURL(url))
	if (file.isNil()) throw new Error('the picture cannot be read')
	// From the colours of the display to those of the style sheet.
	const image = file.bitmapImageRepByConvertingToColorSpaceRenderingIntent($.NSColorSpace.sRGBColorSpace, 0)

	// The colour that most of the window has, out of 60 by 40 points.
	const seen = {}
	for (let x = 0; x < 60; x++) for (let y = 0; y < 40; y++) {
		const colour = image.colorAtXY(Math.floor((x + 0.5) * image.pixelsWide / 60), Math.floor((y + 0.5) * image.pixelsHigh / 40))
		const key = [colour.redComponent, colour.greenComponent, colour.blueComponent].map(part => Math.round(part * 255)).join()
		seen[key] = (seen[key] || 0) + 1
	}
	const most = Object.keys(seen).sort((a, b) => seen[b] - seen[a])[0]
	const style = [0, 2, 4].map(at => parseInt(wanted.slice(at, at + 2), 16))

	const request = $.VNRecognizeTextRequest.alloc.init
	request.recognitionLanguages = $(['en-US'])
	const reader = $.VNImageRequestHandler.alloc.initWithURLOptions(url, $({}))
	if (!reader.performRequestsError($([request]), null)) throw new Error('the text of the picture cannot be read')
	const text = ObjC.unwrap(request.results).map(line => ObjC.unwrap(ObjC.unwrap(line.topCandidates(1))[0].string)).join(' ')

	for (const words of ['Welcome to CashPilot Club', 'Get started']) {
		if (!text.toLowerCase().includes(words.toLowerCase())) throw new Error(`the window does not show "${words}". It shows: ${text.slice(0, 600)}`)
	}
	// The colours of the display can move a value a little. An empty window is 15 away.
	if (most.split(',').some((part, i) => Math.abs(part - style[i]) > 6)) throw new Error(`most of the window has the colour ${most}, not ${style}`)
	return `the first page with an answer of Rust, colour ${most}`
}
JS
