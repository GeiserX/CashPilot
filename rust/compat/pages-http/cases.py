"""Fixed inputs and independent expectations for the nine page routes."""

from dataclasses import dataclass, field

SHARED = ("/", "/setup", "/catalog", "/fleet")
RESTRICTED = ("/settings", "/payouts", "/activity", "/import")


@dataclass(frozen=True)
class Case:
    path: str
    role: str = "owner"
    status: int = 200
    accept_language: str = "en"
    locale: str = "en"
    theme: str = "classic"
    fixture: dict = field(default_factory=dict)

    @property
    def suite(self):
        return "dom" if self.status == 200 else "exact"

    @property
    def base(self):
        return self.fixture.get("base_path", "")

    def request(self):
        return {
            "method": "GET",
            "path": self.path,
            "role": self.role,
            "accept_language": self.accept_language,
            "fixture": self.fixture,
        }


def cases():
    for path in SHARED:
        for role in ("owner", "writer", "viewer", "reader"):
            yield Case(path, role)

    for path in RESTRICTED:
        yield Case(path, status=307 if path == "/import" else 200)
        # The denial precedes preference lookup, even with a saved language.
        for role, lang in (("writer", "en"), ("viewer", "es"), ("reader", "ar"), ("OWNER", "es")):
            yield Case(path, role, 403, lang, fixture={"preferences": {"language": "fr"}})

    for base, lang in (("", "en"), ("/demo", "ar")):
        yield Case("/onboarding", status=303, fixture={"base_path": base, "has_any_users": True})
        yield Case(
            "/onboarding",
            accept_language=lang,
            locale=lang,
            fixture={
                "base_path": base,
                "has_any_users": False,
                "preferences": {"language": "es", "theme": "dark"},
            },
        )

    for path in (*SHARED, *RESTRICTED):
        if path == "/import":
            yield Case(path, status=307, fixture={"base_path": "/demo"})
            continue
        lang = "ar" if path in ("/settings", "/fleet") else "es"
        yield Case(
            path,
            accept_language="fr",
            locale=lang,
            theme="sunrise",
            fixture={
                "base_path": "/demo",
                "preferences": {"language": lang, "theme": "sunrise"},
            },
        )

    yield Case(
        "/fleet",
        "reader",
        accept_language="fr",
        locale="fr",
        fixture={
            "base_path": "/demo",
            "preferences": {"language": "missing", "theme": "missing"},
        },
    )


def select(suite):
    return [case for case in cases() if suite in ("all", case.suite)]
