#!/bin/bash -eu
# Build the Atheris fuzz targets in .clusterfuzzlite/fuzzers/.
#
# The app needs Python 3.12 or newer and the OSS-Fuzz image ships 3.11, so the
# targets run on a uv-managed 3.13 (uv checks the interpreter download against
# its own pinned hashes). Every package comes from uv.lock with
# --require-hashes: the app's runtime dependencies, and Atheris and PyInstaller
# from the lock's `fuzz` group. compile_python_fuzzer then packs each target
# with that interpreter into a single binary in $OUT.

venv=/opt/cashpilot-fuzz
uv venv --python 3.13 "$venv"
export VIRTUAL_ENV=$venv
export PATH="$venv/bin:$PATH"

uv export --frozen --no-dev --no-emit-project --format requirements-txt > /tmp/app-requirements.txt
uv export --frozen --only-group fuzz --no-emit-project --format requirements-txt > /tmp/fuzz-requirements.txt
# --no-build: wheels only, so no build backend comes from PyPI without a hash.
uv pip install --require-hashes --no-build -r /tmp/app-requirements.txt
uv pip install --require-hashes --no-build -r /tmp/fuzz-requirements.txt

# The real catalog entries seed the catalog target. The `_` directories hold
# the translations and rules, which are not entries.
rm -f "$OUT/fuzz_catalog_entry_seed_corpus.zip"
find services -name '*.yml' -not -path 'services/_*' -not -name '_*' -print0 |
	xargs -0 zip -q -j "$OUT/fuzz_catalog_entry_seed_corpus.zip"

for fuzzer in .clusterfuzzlite/fuzzers/fuzz_*.py; do
	# --paths: the targets import the app as the package `app`.
	# --collect-data: app/i18n reads its JSON message files at import.
	# --add-data services: app/ratings.py reads services/_ratings.yml.
	compile_python_fuzzer "$fuzzer" --paths "$SRC/cashpilot" --collect-data app \
		--add-data "$SRC/cashpilot/services:services"
done
