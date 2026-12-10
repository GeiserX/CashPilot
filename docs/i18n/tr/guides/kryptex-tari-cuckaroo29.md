---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Kryptex hesabı oluşturun](https://pool.kryptex.com/?ref=2444cca8). Profile bölümündeki madencilik kullanıcı adınızı kullanın.

<small>Referans bağlantısı: CashPilot'un bakımını yapan kişi bundan komisyon kazanabilir; bu, CashPilot'un ücretsiz kalmasına ve bakımının sürmesine yardımcı olur.</small>

Tari Cuckaroo29 madenciliği için GPU üzerinde lolMiner çalıştırın. Bakiyenizi Kryptex panelinden kontrol edin.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Arşivi indirin ve kaydettiğiniz klasörde bir terminal açın.

`MINING_USERNAME` yerine profilinizdeki madencilik kullanıcı adını, `Worker1` yerine cihazınıza verdiğiniz adı girin. Cihaz adı için `A-Z`, `a-z` veya `0-9` aralıklarından 1 ile 32 karakter kullanın.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Madencilik kullanıcı adınız için Kryptex Pool istatistiklerinden kabul edilen payları kontrol edin.

- Madenci ücreti 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex havuz ücreti 2% (PROP). Kazılan para biriminde minimum ödeme 200 XTM.
- [Kryptex hesabından çekim](https://www.kryptex.com/en/fees). Lightning çekim ücreti %2, asgari çekim tutarı 0.00001 BTC'dir. Diğer yöntemlerin koşulları değişir.
