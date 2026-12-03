---
source_hash: ef81ead730c4
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[Создайте аккаунт Kryptex](https://pool.kryptex.com/?ref=2444cca8). Используйте имя майнера из раздела Profile.

<small>{'text': 'Реферальная ссылка: мейнтейнер CashPilot может получать с неё комиссию, которая помогает CashPilot оставаться бесплатным и поддерживаемым.', 'source': '9f923a7ea8ab'}</small>

Запустите lolMiner на GPU, чтобы майнить Conflux. Проверьте баланс в панели Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Скачайте архив и откройте терминал в папке, в которой он сохранён.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
    --tls on --user MINING_USERNAME/Worker1
```

[Проверьте принятые шары на странице пула.](https://pool.kryptex.com/cfx)

- Комиссия майнера 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Комиссия пула Kryptex 1% (PPS+). Минимальная выплата в исходной монете 1 CFX.
- [Вывод из аккаунта Kryptex](https://www.kryptex.com/en/fees). При выводе через Lightning комиссия составляет 2%, а минимальная сумма — 0.00001 BTC. Условия других способов отличаются.
