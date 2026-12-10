---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Utwórz konto w Kryptex](https://pool.kryptex.com/?ref=2444cca8). Użyj nazwy użytkownika wydobycia z Profile.

<small>Link polecający: opiekun projektu CashPilot może otrzymać z niego prowizję, co pomaga zachować CashPilot jako darmowy i utrzymywany projekt.</small>

Uruchom lolMiner na swoim GPU, aby wydobywać Tari Cuckaroo29. Sprawdź saldo w panelu Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Pobierz archiwum i otwórz terminal w katalogu, w którym je zapisano.

Zastąp `MINING_USERNAME` nazwą użytkownika do wydobycia z profilu, a `Worker1` nazwą swojej maszyny. W nazwie maszyny użyj od 1 do 32 znaków z zakresów `A-Z`, `a-z` lub `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Sprawdź zaakceptowane udziały w statystykach Kryptex Pool dla swojej nazwy użytkownika do kopania.

- Opłata programu wydobywczego 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Opłata puli Kryptex 2% (PROP). Minimalna wypłata w wydobywanej monecie 200 XTM.
- [Wypłaty z konta Kryptex](https://www.kryptex.com/en/fees). W sieci Lightning opłata za wypłatę wynosi 2%, a minimum to 0.00001 BTC. Inne metody mają inne warunki.
