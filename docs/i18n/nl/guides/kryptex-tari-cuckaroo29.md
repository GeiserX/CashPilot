---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Maak een Kryptex-account](https://pool.kryptex.com/?ref=2444cca8). Gebruik je mijnbouwgebruikersnaam uit Profile.

<small>Doorverwijzingslink: de onderhouder van CashPilot kan er een commissie mee verdienen, wat helpt om CashPilot gratis en onderhouden te houden.</small>

Start lolMiner op je GPU om Tari Cuckaroo29 te minen. Bekijk je saldo in het Kryptex-dashboard.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Download het archief en open een terminal in de map waarin je het hebt opgeslagen.

Vervang `MINING_USERNAME` door de mininggebruikersnaam uit je profiel en `Worker1` door een naam voor je machine. Gebruik voor de machinenaam 1 tot 32 tekens uit `A-Z`, `a-z` of `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Bekijk de geaccepteerde shares in de statistieken van Kryptex Pool voor je mininggebruikersnaam.

- Minerkosten 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex-poolkosten 2% (PROP). Minimale uitbetaling in de oorspronkelijke munt 200 XTM.
- [Opnames uit het Kryptex-account](https://www.kryptex.com/en/fees). Via Lightning bedragen de opnamekosten 2% en is de minimumopname 0.00001 BTC. Bij andere methoden gelden andere voorwaarden.
