#!/bin/sh
# Stands in for cashpilot-tools where a test looks at the release's steps, not at the text of the
# copies: that is tested in rust/tools and in the install-files job of test.yml.
[ "$1" = old-compose ] && [ $# = 3 ] && cp "$2" "$3"
