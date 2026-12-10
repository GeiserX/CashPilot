from app import catalog
from tests.referral_links import links_in, other_signup_links, referral_services


def test_catalog_text_offers_only_the_referral_signup_link():
    providers = referral_services()
    tables = {locale: catalog._i18n_table(locale) for locale in catalog.LOCALES}
    failures = []
    for service in providers:
        for key, english in catalog.translatable_strings(service).items():
            # Credential hints appear on a different screen from the referral link.
            if key.endswith(".collector.credential_hint"):
                continue
            strings = [(catalog.SOURCE_LOCALE, english)]
            strings.extend((locale, table[key][0]) for locale, table in tables.items() if key in table)
            for locale, value in strings:
                failures.extend(f"{locale}: {key}: {link}" for link in other_signup_links(links_in(value), service))
    assert not failures, f"{len(failures)} alternate sign-up links:\n" + "\n".join(failures)
