# The answers of the Python helpers

Desktop 4.0.7 and older ran two Python programs in containers: the one that writes the filter of
the LAN fence (worker image 3.7.0) and the one that reads the connections of an earner
(`app/procnet.py` in `python:3.15-alpine`). These files are what they answered, recorded once on
1 January 2027. `../published_helpers.rs` gives the same input to the worker image that Desktop
pins now.

- `fence.json`: for each set of rules its settings, the table that was there before (`before`, the
  name of another case), the answer, and the tables of the kernel after it.
- `files/`: the routes and the IPv6 addresses that the helper read.
- `proc/made`, `proc/none`: made-up `/proc/net` files. `proc/kernel`: those that a kernel wrote for
  two test containers that talked to each other.
- `probe.json`: for each case which files it read, its settings and the answer.
