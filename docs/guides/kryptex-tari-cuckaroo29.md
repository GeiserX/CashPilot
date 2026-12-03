# Kryptex Pool (Tari Cuckaroo29)

[Create a Kryptex account](https://pool.kryptex.com/?ref=2444cca8). Use your mining username from Profile.

<small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

Run lolMiner on your GPU to mine Tari Cuckaroo29. Check your balance in the Kryptex dashboard.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Download the archive and open a terminal in the folder where you saved it.

Replace `MINING_USERNAME` with the mining username from your profile and `Worker1` with a name for your rig. Use 1 to 32 characters from `A-Z`, `a-z`, or `0-9` for the rig name.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

[Check the pool page for accepted shares.](https://pool.kryptex.com/xtm-c29)

- Miner fee 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex Pool fee 2% (PROP). Native coin payout minimum 200 XTM.
- [Kryptex account withdrawals](https://www.kryptex.com/en/fees). Lightning has a 2% withdrawal fee and a 0.00001 BTC minimum. Other methods vary.
