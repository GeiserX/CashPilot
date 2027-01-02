# Asset compatibility

[web.json](web.json) and [desktop.json](desktop.json) record the two original
snapshots. For the 4.0.7 service and translation checks see the
[catalog tests](../../crates/catalog/README.md).

## Coverage

The fixtures store SHA-256 digests. Every YAML file under `services/` is
included, including schema, ratings, retired services and all referral fields.
Both revisions have 78 services, 75 signup URLs, 47 codes, two manual code
entries and 34 image digests. The 75 referral blocks match across revisions.

Each of 20 languages has its own file, key set and format signature. The web UI
has 3,544 keys and its catalog has 1,560. Desktop has 2,813 UI keys and 1,558
catalog keys. Format signatures cover ICU arguments, plural and select branches,
nested arguments, number markers and catalog shell substitutions. Desktop also
covers its 19 translation source hash files, 11 overlay appends and the empty
image pin map. After applying the appends, the pinned Desktop copy still differs
from web in Bitping, Honeygain, Repocket, Storj and all 20 catalog translations.
