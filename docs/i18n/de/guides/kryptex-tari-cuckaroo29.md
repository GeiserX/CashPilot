---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Erstelle ein Kryptex-Konto](https://pool.kryptex.com/?ref=2444cca8). Verwende deinen Mining-Benutzernamen aus Profile.

<small>Empfehlungslink: Der Maintainer von CashPilot kann damit eine Provision verdienen, was hilft, CashPilot kostenlos und gepflegt zu halten.</small>

Starte lolMiner auf deiner GPU, um Tari Cuckaroo29 zu minen. Prüfe dein Guthaben im Kryptex-Dashboard.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Lade das Archiv herunter und öffne ein Terminal in dem Ordner, in dem es liegt.

Ersetze `MINING_USERNAME` durch den Mining-Benutzernamen aus deinem Profil und `Worker1` durch einen Namen für diese Maschine. Verwende für den Namen 1 bis 32 Zeichen aus `A-Z`, `a-z` oder `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Prüfe die angenommenen Shares in der Kryptex-Pool-Statistik für deinen Mining-Benutzernamen.

- Miner-Gebühr 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex-Poolgebühr 2% (PROP). Mindestauszahlung in der ursprünglichen Währung 200 XTM.
- [Auszahlungen vom Kryptex-Konto](https://www.kryptex.com/en/fees). Bei Lightning beträgt die Gebühr 2 % und der Mindestauszahlungsbetrag 0.00001 BTC. Andere Methoden können abweichen.
