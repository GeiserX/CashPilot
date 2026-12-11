---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Crea un account Kryptex](https://pool.kryptex.com/?ref=2444cca8). Usa il nome utente di mining da Profile.

<small>Link referral: il maintainer di CashPilot può guadagnare una commissione grazie a questo link, il che aiuta a mantenere CashPilot gratuito e a garantirne la manutenzione.</small>

Esegui lolMiner sulla tua GPU per minare Tari Cuckaroo29. Controlla il saldo nella dashboard di Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Scarica l’archivio e apri un terminale nella cartella in cui lo hai salvato.

Sostituisci `MINING_USERNAME` con il nome utente di mining del profilo e `Worker1` con un nome per la tua macchina. Per il nome della macchina usa da 1 a 32 caratteri tra `A-Z`, `a-z` e `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Controlla le share accettate nelle statistiche di Kryptex Pool per il tuo nome utente di mining.

- Commissione del miner 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Commissione del pool Kryptex 2% (PROP). Pagamento minimo nella valuta nativa 200 XTM.
- [Prelievi dall’account Kryptex](https://www.kryptex.com/en/fees). Su Lightning la commissione è del 2% e il prelievo minimo è di 0.00001 BTC. Le condizioni variano per gli altri metodi.
