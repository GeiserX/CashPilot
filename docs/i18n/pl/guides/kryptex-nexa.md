---
source_hash: 263590d1f592
---
# Kryptex Pool (Nexa) { #kryptex-pool-nexa }

[Utwórz konto w Kryptex](https://pool.kryptex.com/?ref=2444cca8). Użyj nazwy użytkownika wydobycia z Pool Workers. Link rejestracyjny to link polecający.

Uruchom lolMiner na swoim GPU, aby wydobywać Nexa. Wpisz saldo z Kryptex ręcznie.

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo NEXA --pool nexa.kryptex.network:8026 \
  --tls on --user MINING_USERNAME.Worker1
```

[Sprawdź przyjęte udziały na stronie puli.](https://pool.kryptex.com/nexa)

- Opłata programu wydobywczego 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Opłata puli Kryptex 3% (PPS+). Minimalna wypłata w wydobywanej monecie 20000 NEXA.
- [Wypłaty z konta Kryptex](https://www.kryptex.com/en/fees). 0.00001 BTC przez Lightning (inne metody się różnią).
