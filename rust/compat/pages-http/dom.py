"""Extract only the common page frame. Never use this for full response credit."""

from html.parser import HTMLParser


class Frame(HTMLParser):
    def __init__(self):
        super().__init__()
        self.documents = []
        self.headings = []
        self.import_targets = []
        self.import_headings = []
        self.tabs = []
        self.actions = []
        self.badges = []
        self.in_topnav = False
        self.in_topbar = False
        self.capture = None

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        classes = (attrs.get("class") or "").split()
        if tag == "html":
            self.documents.append((attrs.get("lang"), attrs.get("dir"), attrs.get("data-theme")))
        elif tag == "header":
            self.in_topbar = "topbar" in classes
        elif tag == "nav":
            self.in_topnav = "topnav" in classes
        elif tag == "a":
            link = (attrs.get("href"), "active" in classes)
            if self.in_topnav:
                self.tabs.append(link)
            if "topbar-add" in classes:
                self.actions.append(link)
        elif tag == "span" and self.in_topbar and "badge" in classes:
            for role in ("owner", "writer", "viewer", "reader"):
                if f"badge-{role}" in classes:
                    self.badges.append(role)
        elif tag == "section" and attrs.get("id") == "set-import":
            self.import_targets.append(attrs.get("aria-labelledby"))
        elif tag == "h1":
            self.capture = (tag, self.headings, [])
        elif tag == "h2" and attrs.get("id") == "h-import":
            self.capture = (tag, self.import_headings, [])

    def handle_data(self, data):
        if self.capture:
            self.capture[2].append(data)

    def handle_endtag(self, tag):
        if tag == "header":
            self.in_topbar = False
        if tag == "nav":
            self.in_topnav = False
        if self.capture and self.capture[0] == tag:
            _, headings, chunks = self.capture
            headings.append(" ".join("".join(chunks).split()))
            self.capture = None


def project(side, case, html):
    frame = Frame()
    frame.feed(html)
    frame.close()

    def require(name, expected):
        actual = getattr(frame, name)
        if actual != expected:
            raise ValueError(f"{side} {name} expected {expected!r}, got {actual!r}")

    require("documents", [(case.locale, "rtl" if case.locale == "ar" else "ltr", case.theme)])
    if not frame.headings or not frame.headings[0]:
        raise ValueError(f"{side} missing page heading")

    # The owner has a separate Setup action. Other callers get a Setup tab.
    tabs = []
    actions = []
    badges = []
    if case.path != "/onboarding":
        tabs = ["/", "/fleet", "/catalog"]
        if side == "Tower":
            # Browsers came after the pinned Python release. Every role sees the tab.
            tabs.append("/browsers")
        badges = [case.role]
        if case.role == "owner":
            tabs.extend(("/payouts", "/activity", "/settings"))
            actions = ["/setup"]
        else:
            tabs.append("/setup")
    require("tabs", [(case.base + path, path == case.path) for path in tabs])
    require("actions", [(case.base + path, path == case.path) for path in actions])
    require("badges", badges)
    require("import_targets", ["h-import"] if case.path == "/settings" else [])
    if case.path == "/settings":
        if len(frame.import_headings) != 1 or not frame.import_headings[0]:
            raise ValueError(f"{side} missing or ambiguous import heading")
    else:
        require("import_headings", [])
    # The onboarding template has additional headings for later wizard steps.
    return {"first h1": frame.headings[0], "import heading": frame.import_headings}
