Chart.js 4.4.8, served by the CashPilotClub dashboard from /static so no page
loads a script from a CDN.

File:    chart.umd.js, byte for byte the dist/chart.umd.js of the npm package
         chart.js@4.4.8 (already minified upstream).
Source:  https://registry.npmjs.org/chart.js/-/chart.js-4.4.8.tgz
         npm integrity sha512-IkGZlVpXP+83QpMm4uxEiGqSI7jFizwVtF3+n5Pc3k7sMO+tkd0qxh2OzLhenM0K80xtmAONWGBn082EiBQSDA==
sha256:  e4cf4d144b222634f2e64ff707cd57b953f8de4b65b231cd5ac6bde114648e4d
sha384:  sitkSLEO56SJYRloHWybrHos3JVvByQSlOZYJ1HiExytjxUlVOernDbpQcOgwtW8
         (the integrity= value in app/templates/base.html)
Licence: MIT, see LICENSE.txt.

The page used to load https://cdn.jsdelivr.net/npm/chart.js@4.4.8/dist/chart.umd.min.js.
jsDelivr serves that name as this same file with a comment header added.

To upgrade: replace chart.umd.js with dist/chart.umd.js of the new release,
update this file and LICENSE.txt, and set the new sha384 in base.html.
