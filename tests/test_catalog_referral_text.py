from app import catalog
from tests.referral_links import links_in, other_signup_links, referral_services


def sources(node, path):
    if isinstance(node, dict):
        for key, value in node.items():
            child_path = f"{path}.{key}"
            if key == "source" and isinstance(value, str):
                yield child_path, value
            yield from sources(value, child_path)
    elif isinstance(node, list):
        for index, value in enumerate(node):
            yield from sources(value, f"{path}.{index}")


def test_catalog_text_offers_only_the_referral_signup_link():
    providers = referral_services()
    tables = {locale: catalog._i18n_table(locale) for locale in catalog.LOCALES}
    failures = []
    for service in providers:
        for path, url in sources(service, service["slug"]):
            failures.extend(f"{path}: {link}" for link in other_signup_links(links_in(url), service))
        for key, english in catalog.translatable_strings(service).items():
            strings = [(catalog.SOURCE_LOCALE, english)]
            strings.extend((locale, table[key][0]) for locale, table in tables.items() if key in table)
            for locale, value in strings:
                links = other_signup_links(
                    links_in(value), service, grass_claim_reminder=key == "grass.obligations.claim-stage2-usdc.how"
                )
                failures.extend(f"{locale}: {key}: {link}" for link in links)
    assert not failures, f"{len(failures)} alternate sign-up links:\n" + "\n".join(failures)
