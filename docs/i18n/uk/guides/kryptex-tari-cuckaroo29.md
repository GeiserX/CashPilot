---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Створіть обліковий запис Kryptex](https://pool.kryptex.com/?ref=2444cca8). Використайте ім’я майнера з розділу Profile.

<small>Реферальне посилання: супровідник CashPilot може отримувати з нього комісію, що допомагає зберігати CashPilot безкоштовним і підтримуваним.</small>

Запустіть lolMiner на GPU, щоб майнити Tari Cuckaroo29. Перевірте баланс у панелі Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Завантажте архів і відкрийте термінал у папці, де його збережено.

Замініть `MINING_USERNAME` ім’ям майнера з профілю, а `Worker1` — назвою своєї установки. Для назви установки використовуйте від 1 до 32 символів із діапазонів `A-Z`, `a-z` і `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Перевірте прийняті шари у статистиці Kryptex Pool за своїм іменем користувача для майнінгу.

- Комісія майнера 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Комісія пулу Kryptex 2% (PROP). Мінімальна виплата у видобутій монеті 200 XTM.
- [Виведення з облікового запису Kryptex](https://www.kryptex.com/en/fees). Для Lightning комісія за виведення становить 2%, а мінімальна сума — 0.00001 BTC. Умови інших способів відрізняються.
