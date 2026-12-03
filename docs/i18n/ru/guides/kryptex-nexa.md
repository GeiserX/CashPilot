---
source_hash: 263590d1f592
---
# Kryptex Pool (Nexa) { #kryptex-pool-nexa }

[Создайте аккаунт Kryptex](https://pool.kryptex.com/?ref=2444cca8). Используйте имя майнера из раздела Pool Workers. Ссылка регистрации реферальная.

Запустите lolMiner на GPU, чтобы майнить Nexa. Введите баланс Kryptex вручную.

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo NEXA --pool nexa.kryptex.network:8026 \
  --tls on --user MINING_USERNAME.Worker1
```

[Проверьте принятые шары на странице пула.](https://pool.kryptex.com/nexa)

- Комиссия майнера 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Комиссия пула Kryptex 3% (PPS+). Минимальная выплата в исходной монете 20000 NEXA.
- [Вывод из аккаунта Kryptex](https://www.kryptex.com/en/fees). 0.00001 BTC через Lightning (у других способов по-разному).
