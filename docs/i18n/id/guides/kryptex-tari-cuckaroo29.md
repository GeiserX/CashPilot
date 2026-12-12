---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Buat akun Kryptex](https://pool.kryptex.com/?ref=2444cca8). Gunakan nama pengguna penambangan dari Profile.

<small>Tautan referal: pengelola CashPilot mungkin mendapat komisi darinya, yang membantu CashPilot tetap gratis dan terawat.</small>

Jalankan lolMiner pada GPU Anda untuk menambang Tari Cuckaroo29. Periksa saldo Anda di dasbor Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Unduh arsip lalu buka terminal di folder tempat Anda menyimpannya.

Ganti `MINING_USERNAME` dengan nama pengguna penambangan dari profil Anda dan `Worker1` dengan nama rig Anda. Gunakan 1 hingga 32 karakter dari `A-Z`, `a-z`, atau `0-9` untuk nama rig.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Periksa share yang diterima di statistik Kryptex Pool untuk nama pengguna penambangan Anda.

- Biaya penambang 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Biaya pool Kryptex 2% (PROP). Pembayaran minimum dalam koin asli 200 XTM.
- [Penarikan dari akun Kryptex](https://www.kryptex.com/en/fees). Untuk Lightning, biaya penarikan 2% dan penarikan minimum 0.00001 BTC. Ketentuan metode lain berbeda.
