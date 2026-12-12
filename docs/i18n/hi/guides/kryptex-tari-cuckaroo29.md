---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Kryptex खाता बनाएँ](https://pool.kryptex.com/?ref=2444cca8). Profile से अपना माइनिंग यूज़रनेम लें।

<small>रेफ़रल लिंक: CashPilot के मेंटेनर को इससे कमीशन मिल सकता है, जो CashPilot को मुफ़्त रखने और उसका रखरखाव जारी रखने में मदद करता है।</small>

Tari Cuckaroo29 माइन करने के लिए अपने GPU पर lolMiner चलाएँ। Kryptex डैशबोर्ड में अपना बैलेंस देखें।

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

आर्काइव डाउनलोड करें और जिस फ़ोल्डर में उसे सहेजा है, वहीं टर्मिनल खोलें।

`MINING_USERNAME` की जगह अपनी प्रोफ़ाइल वाला माइनिंग यूज़रनेम और `Worker1` की जगह अपनी माइनिंग मशीन का नाम लिखें। मशीन के नाम के लिए `A-Z`, `a-z` या `0-9` से 1 से 32 वर्ण चुनें।

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

अपने माइनिंग उपयोगकर्ता नाम के लिए Kryptex Pool के आँकड़ों में स्वीकार किए गए शेयर देखें।

- माइनर शुल्क 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex पूल शुल्क 2% (PROP). मूल कॉइन में न्यूनतम भुगतान 200 XTM.
- [Kryptex खाते से निकासी](https://www.kryptex.com/en/fees). Lightning पर निकासी शुल्क 2% और न्यूनतम निकासी 0.00001 BTC है। दूसरे तरीकों की दरें अलग हैं।
