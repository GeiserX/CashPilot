---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Gumawa ng Kryptex account](https://pool.kryptex.com/?ref=2444cca8). Gamitin ang mining username sa Profile.

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilot, na tumutulong para manatiling libre at maalagaan ang CashPilot.</small>

Patakbuhin ang lolMiner sa iyong GPU para magmina ng Tari Cuckaroo29. Tingnan ang balanse sa dashboard ng Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

I-download ang archive at magbukas ng terminal sa folder kung saan mo ito na-save.

Palitan ang `MINING_USERNAME` ng mining username mula sa profile mo at ang `Worker1` ng pangalan ng rig mo. Gumamit ng 1 hanggang 32 na character mula sa `A-Z`, `a-z`, o `0-9` sa pangalan ng rig.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Tingnan ang mga tinanggap na share sa stats ng Kryptex Pool para sa iyong mining username.

- Bayad sa miner 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Bayad sa Kryptex Pool 2% (PROP). Minimum na payout sa katutubong coin 200 XTM.
- [Mga withdrawal mula sa Kryptex account](https://www.kryptex.com/en/fees). Sa Lightning, 2% ang bayad at 0.00001 BTC ang pinakamababang halaga ng pag-withdraw. Iba-iba ang singil sa ibang paraan.
