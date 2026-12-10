---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[أنشئ حسابًا في Kryptex](https://pool.kryptex.com/?ref=2444cca8). استخدم اسم مستخدم التعدين من Profile.

<small>رابط إحالة: قد يحصل القائم على صيانة CashPilot على عمولة منه، وهذا يساعد على إبقاء CashPilot مجانيًا ومُصانًا.</small>

شغّل lolMiner على GPU لتعدين Tari Cuckaroo29. تحقق من رصيدك في لوحة تحكم Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

نزّل الأرشيف وافتح نافذة طرفية في المجلد الذي حفظته فيه.

استبدل `MINING_USERNAME` باسم مستخدم التعدين من ملفك الشخصي، و`Worker1` باسم لجهاز التعدين. اختر اسمًا من 1 إلى 32 حرفًا من `A-Z` أو `a-z` أو `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

تحقّق من الأسهم المقبولة في إحصاءات Kryptex Pool الخاصة باسم مستخدم التعدين لديك.

- رسوم برنامج التعدين 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- رسوم مجمّع Kryptex 2% (PROP). الحد الأدنى للدفع بالعملة الأصلية 200 XTM.
- [السحب من حساب Kryptex](https://www.kryptex.com/en/fees). للتحويل عبر Lightning، الرسوم 2% والحد الأدنى للسحب 0.00001 BTC. تختلف الطرق الأخرى.
