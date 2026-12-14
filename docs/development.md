# Development

Contributions are welcome. To add a new service:

1. Start the entry with `python scripts/new_service.py <category> <slug> --name "Name"` (add `--image name:1.2.3@sha256:<digest>` for a Docker earner). It writes `services/<category>/<slug>.yml` with every field a new entry needs, a guide stub and a test stub. Replace every `TODO(scaffold)` with a fact from the provider's own pages, following `services/_schema.yml`
2. Redraw the guide from the filled entry with `python scripts/new_service_stub.py <slug> --force`, then write the parts that need a human (CI fails if a service has no guide)
3. Run `python scripts/check_catalog_intake.py`. CI runs it too, and fails a new entry with an image missing its tag or digest, a referral programme without its code, or no `terms` block (the terms page, the date it was read and the VM verdict)
4. Regenerate the service tables in the README with `python scripts/generate_readme_tables.py`, and the guide navigation and index with `python scripts/sync_docs_nav.py` (CI fails if either drifts from the YAML)
5. Submit a pull request

Use an explicit update channel on every new image. Prefer a versioned tag. For a latest-only publisher, use `name:latest@sha256:<digest>` after checking the manifest index. Renovate follows that tag. A bare digest gives no evidence of which tag to follow.

For Desktop, change a floating web tag and its Desktop pin together. Renovate only refreshes the digest in the overlay. If a web file has a hold, review and rebuild the held copy or drop the hold, then reconcile `web_sha256` before merging. Socket proxy changes need dashboard approval after review against the socket policy. Changes under `images/*/Dockerfile` increment the corresponding `REVISION` through Renovate. The publication checks still enforce the input hashes.

For bug reports and feature requests, open an issue on GitHub.

For UI work, `uv run python scripts/ui_demo_seed.py /tmp/cp-demo --serve 8100` serves the app with invented demo data (login `demo` / `demo-password-1`), and never touches a real data dir.
`node scripts/ui_screenshots.mjs http://127.0.0.1:8100 /tmp/shots all` then takes full-page shots of every page and state in every theme in `app/themes.json`: Classic night (the default, no suffix), then `-dark`, `-light`, `-sunrise` and `-warm`. Pass one theme id instead of `all` for just that one. `CP_SCALE=2` takes retina shots, `CP_SHOT_ONLY=<regex>` picks states.
`node scripts/ui_demo_export.mjs http://127.0.0.1:8100 /tmp/demo` writes the read-only web demo: the pages a viewer sees (signed in as `guest`), their assets and every API answer they read, as static files to serve under `/demo/`. The site at cashpilot.club/demo/ is this output. Re-export it after a UI change so the demo and the README screenshots show the same data.

## Translating the docs

The docs site is in English and 19 other languages. Each language lives at its own path (`/es/`, `/ja/`…) and is a separate build of the same pages, made by `.github/scripts/docs-i18n.py`. A page with no translation shows the English page with a note.

To translate a page, or to fix a translation:

1. Write the page at `docs/i18n/<lang>/<path>.md`, for example `docs/i18n/es/faq.md` for `docs/faq.md`. The language codes are the `lang` values of `extra.alternate` in `zensical.toml`. Use the words in `i18n/glossary.yml`.
2. Put the English page's hash in the front matter: `source_hash: <hash>`. `check` prints the hash it expects when a page has none. When the English page changes later, the translation shows a note that links the newer English page until someone updates it.
3. Never translate code blocks, inline code, commands, environment variables, file paths or link targets. Referral links stay exactly as they are, and their disclosure lines are translated in full.
   Copy each count marker such as `<!-- n:docker -->21<!-- /n -->` as it is: the build fills in the number from the catalog, and `check` fails on a count typed without its marker.
4. Keep each heading's English id, so links into the page still work: `## Preguntas frecuentes { #frequently-asked-questions }`. After an English build, `python .github/scripts/docs-i18n.py anchors faq.md` lists them.
5. Translate the navigation labels and the notes in `docs/i18n/<lang>/locale.toml`.
6. Run the same checks as CI:

```bash
python -I .github/scripts/docs-i18n.py check
python -m zensical build --clean --strict
python -I .github/scripts/docs-i18n.py build
python -I .github/scripts/site-check.py site
```

Pages that stay in English on purpose are listed in `docs/i18n/config.toml`.
