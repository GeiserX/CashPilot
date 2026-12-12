# shellcheck shell=bash
# Sourced by window.sh on the synthetic Settings sample in disposable Xvfb.
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    echo "Source review.sh from the disposable window check." >&2
    exit 1
fi

# Each navigation or submission focuses cp-screen. Back to Settings and the
# closed CSV summary precede the picker or the consent checkbox.
review_keys() {
    timeout 5s xdotool key --delay 120 "$@"
}

review_totals() {
    # PSM 6 keeps the two committed columns on one line. Exclude individual
    # source balances and the labelled, three-amount Before and After rows.
    expect_text "^[[:space:]]*$1[[:space:]]*USD[[:space:]]+$2[[:space:]]*USD[[:space:]]*$" 6
}

review_picker() {
    # Wait for a fresh list before accepting even unchanged amounts.
    expect_text 'select up to 256 rows' 6
    review_totals "$1" "$2"
}

review_history() {
    # Check both sources. Type ahead to All history in the scope select,
    # then activate Preview changes.
    review_keys Tab Tab Tab space Tab space Tab a Tab Return
    expect_text 'count these rows as one account' 6
    review_totals 24 4

    # Keep focus on the CSV summary while scrolling the scope into view.
    # Only a history preview shows the first retained day.
    review_keys Tab Tab
    review_keys --repeat 7 Down
    expect_text 'first retained day' 6
    review_keys Tab
    expect_text 'approve the grouping' 6
}

expect_text 'committed history.*repocket|service[[:space:]]+repocket' 6
review_totals 24 4
review_history
# Leave consent unchecked and activate Cancel.
review_keys Tab Return
review_picker 24 4

# Rebuild the proposal in the same host. Check consent, skip Cancel and
# activate the newly enabled Confirm button.
review_history
review_keys space Tab Tab Return
review_picker 12 2
