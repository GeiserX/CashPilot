---
source_hash: 7b01a534e21d
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[أنشئ حسابًا في Kryptex](https://pool.kryptex.com/?ref=2444cca8). استخدم اسم مستخدم التعدين من Profile.

<small>{'text': 'رابط إحالة: قد يحصل القائم على صيانة CashPilot على عمولة منه، وهذا يساعد على إبقاء CashPilot مجانيًا ومُصانًا.', 'source': '9f923a7ea8ab'}</small>

شغّل lolMiner على GPU لتعدين Tari Cuckaroo29. تحقق من رصيدك في لوحة تحكم Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

نزّل الأرشيف وافتح نافذة طرفية في المجلد الذي حفظته فيه.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

[تحقق من الأسهم المقبولة في صفحة المجمّع.](https://pool.kryptex.com/xtm-c29)

- رسوم برنامج التعدين 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- رسوم مجمّع Kryptex 2% (PROP). الحد الأدنى للدفع بالعملة الأصلية 200 XTM.
- [السحب من حساب Kryptex](https://www.kryptex.com/en/fees). للتحويل عبر Lightning، الرسوم 2% والحد الأدنى للسحب 0.00001 BTC. تختلف الطرق الأخرى.
