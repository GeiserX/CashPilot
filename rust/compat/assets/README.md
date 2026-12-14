# Asset compatibility

Run `python3 rust/compat/assets/check.py` from CashPilot to compare the working
tree with the reviewed web fixture. Python 3.8+ needs only the standard library.
Git is needed only for revision reads. A successful check exits 0, drift exits
1 and an unreadable or unsupported input exits 2. Diagnostics omit asset values.

## Check a migration

Point the checker at two repository-shaped trees. A candidate replaces the
fixture comparison for its repository. For a migration gate, use the exact
source that produced the candidate, so intentional upstream changes are
accepted when they reach both trees. Each file must match byte for byte,
including comments, source stamps, line endings and final newlines.

```sh
python3 rust/compat/assets/check.py --source . --candidate /path/to/export
```

Add `--desktop ../CashPilot-Desktop --desktop-candidate /path/to/desktop-export`
to compare Desktop independently. Omit the candidate flags to reproduce the
two historical baselines from local Git objects without switching checkouts.

```sh
python3 rust/compat/assets/check.py --source . --revision c3c833f4 \
  --desktop ../CashPilot-Desktop --desktop-revision 26eaf87a
```

For an intentional baseline change, review the upstream asset diff first.
Run with `--snapshot web` or `--snapshot desktop` and the relevant source and
revision flags. Save stdout to a temporary file, check the exit status, review
the fixture diff and replace the corresponding JSON file. Update the revisions
and counts here and rerun both checks. Keep the snapshot check scoped to the
reviewed revisions when the live catalog evolves independently.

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

The checker reads the generated flat catalog YAML with JSON-quoted strings.
It fingerprints service and overlay files as raw bytes. Referral and image
markers use the current indentation for diagnostics. Keep the native catalog,
translation and Desktop sync checks for schema, attribution, translation
freshness, overlay application and pin validity. This check does not run or
evaluate a renderer, resolve images or contact providers.
