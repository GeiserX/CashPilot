---
source_hash: c2c0ac63e1b7
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[Создайте аккаунт Kryptex](https://pool.kryptex.com/?ref=2444cca8). Используйте имя майнера из раздела Pool Workers. Ссылка регистрации реферальная.

Запустите lolMiner на GPU, чтобы майнить Conflux. Введите баланс Kryptex вручную.

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
  --tls on --user MINING_USERNAME.Worker1
```

[Проверьте принятые шары на странице пула.](https://pool.kryptex.com/cfx)

- Комиссия майнера 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Комиссия пула Kryptex 1% (PPS+). Минимальная выплата в исходной монете 1 CFX.
- [Вывод из аккаунта Kryptex](https://www.kryptex.com/en/fees). 0.00001 BTC через Lightning (у других способов по-разному).
