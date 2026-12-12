# Shared dashboard

Both hosts render `Dashboard` with `Snapshot` and `Labels`. Supply chronological
`Snapshot.daily` points with a local date, a formatted `Amount` and its finite,
nonnegative `value` in the summary currency. `Labels.daily` names the chart.
The dashboard displays up to 30 recent days below services for priced or
partially priced totals. Missing history hides the chart. Measured zeros
remain selectable on the baseline.

Tab into the chart and use arrow keys, or tap a column, to inspect its date
and amount. The latest day starts selected. Narrow layouts wrap the days
in reading order and keep a common scale. Include `DASHBOARD_CSS` for the
native radio controls and SVG bars to work together without scripts.
