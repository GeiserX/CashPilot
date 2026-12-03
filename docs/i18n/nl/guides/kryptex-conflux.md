---
source_hash: c2c0ac63e1b7
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[Maak een Kryptex-account](https://pool.kryptex.com/?ref=2444cca8). Gebruik je mijnbouwgebruikersnaam uit Pool Workers. De aanmeldlink is een doorverwijslink.

Start lolMiner op je GPU om Conflux te minen. Vul het saldo van Kryptex handmatig in.

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
  --tls on --user MINING_USERNAME.Worker1
```

[Controleer de geaccepteerde shares op de poolpagina.](https://pool.kryptex.com/cfx)

- Minerkosten 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Kryptex-poolkosten 1% (PPS+). Minimale uitbetaling in de oorspronkelijke munt 1 CFX.
- [Opnames uit het Kryptex-account](https://www.kryptex.com/en/fees). 0.00001 BTC via Lightning (andere methoden verschillen).
