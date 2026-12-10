---
source_hash: 750fb3d0ee9e
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[Buat akun Kryptex](https://pool.kryptex.com/?ref=2444cca8). Gunakan nama pengguna penambangan dari Profile.

<small>Tautan referal: pengelola CashPilot mungkin mendapat komisi darinya, yang membantu CashPilot tetap gratis dan terawat.</small>

Jalankan lolMiner pada GPU Anda untuk menambang Conflux. Periksa saldo Anda di dasbor Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Unduh arsip lalu buka terminal di folder tempat Anda menyimpannya.

Ganti `MINING_USERNAME` dengan nama pengguna penambangan dari profil Anda dan `Worker1` dengan nama rig Anda. Gunakan 1 hingga 32 karakter dari `A-Z`, `a-z`, atau `0-9` untuk nama rig.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
    --tls on --user MINING_USERNAME/Worker1
```

Periksa share yang diterima di statistik Kryptex Pool untuk nama pengguna penambangan Anda.

- Biaya penambang 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Biaya pool Kryptex 1% (PPS+). Pembayaran minimum dalam koin asli 1 CFX.
- [Penarikan dari akun Kryptex](https://www.kryptex.com/en/fees). Untuk Lightning, biaya penarikan 2% dan penarikan minimum 0.00001 BTC. Ketentuan metode lain berbeda.
