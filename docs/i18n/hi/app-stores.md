---
source_hash: 07950ab5fb39
---
# ऐप स्टोर { #app-stores }

आप कई होम-सर्वर सिस्टम के ऐप स्टोर से CashPilot इंस्टॉल कर सकते हैं।
स्थानीय वर्कर वाले पैकेज डैशबोर्ड (`drumsergio/cashpilot`) और वर्कर
(`drumsergio/cashpilot-worker`) इंस्टॉल करते हैं। वर्कर सेवा कंटेनरों को शुरू और बंद
करता है। Unraid टेम्पलेट और CasaOS व Runtipi पैकेज भी
`docker-compose.yml` से Docker socket proxy इंस्टॉल करते हैं, इसलिए उनका वर्कर
कभी सीधा Docker socket नहीं रखता। TrueNAS ऐप और
CasaOS ऐप स्टोर के खुले pull request वाला पैकेज अब भी Docker
socket को सीधे वर्कर में माउंट करते हैं।

आप कोई भी स्टोर इस्तेमाल करें, डैशबोर्ड को अपने LAN या VPN पर ही रखें। यह वर्कर को
आदेश दे सकता है, और वर्कर होस्ट पर Docker चलाता है। जहाँ वर्कर खुद
socket रखता है, वहाँ यह होस्ट पर root के बराबर है।

## आज उपलब्ध { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid के लिए लाइसेंस चाहिए। अगर आपके पास अभी लाइसेंस नहीं है, तो आप इसे हमारे [रेफ़रल लिंक](https://unraid.net/pricing?via=b4de8c) से ख़रीद सकते हैं। रेफ़रल लिंक: CashPilotClub को लाइसेंस का 10% मिलता है, इससे आपको कोई अतिरिक्त ख़र्च नहीं होता।

Apps टैब में **CashPilot** खोजें और तीन टेम्पलेट इंस्टॉल करें:
`cashpilot` (डैशबोर्ड), `cashpilot-socket-proxy` और `cashpilot-worker`।

proxy के **Policy** फ़ोल्डर को उसके डिफ़ॉल्ट,
`/mnt/user/appdata/cashpilot-socket-proxy`, पर ही रहने दें। नीचे दिए आदेश, टेम्पलेट का
overview और वर्कर के अपडेट के चरण, सभी इसी फ़ोल्डर का इस्तेमाल करते हैं। किसी दूसरे फ़ोल्डर में
proxy को कोई policy नहीं मिलती और वह कोई socket उपलब्ध नहीं कराता।

1. Unraid टर्मिनल से proxy की policy लिखें। आदेश
   `cashpilot-socket-proxy` टेम्पलेट के overview में है। यह वर्कर इमेज से
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` लिखता है
   और policy का fingerprint प्रिंट करता है। अगर आदेश विफल हो,
   तो यहीं रुक जाएँ। उसके सफल होने के बाद, फ़ाइल को उसकी जगह पर ले जाएँ।

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. `cashpilot-socket-proxy` इंस्टॉल करें। यह अकेला कंटेनर है जो
   `/var/run/docker.sock` को, read-only, माउंट करता है, और इसका कोई नेटवर्क नहीं है।
3. `cashpilot` इंस्टॉल करें, फिर `cashpilot-worker`। दोनों पर एक ही
   `CASHPILOT_API_KEY` सेट करें, और fingerprint को वर्कर के
   **Proxy policy fingerprint** में डालें। वर्कर और proxy होस्ट का
   फ़ोल्डर `/var/run/cashpilot-docker` साझा करते हैं, जहाँ proxy फ़िल्टर किया हुआ
   socket उपलब्ध कराता है।

वर्कर डिफ़ॉल्ट रूप से अपने कमाई ऐप को आपके LAN से अलग सुरक्षा घेरे में रखता है (**LAN isolation**
`auto` है)। **Settings**, **Docker**, **Preserve user defined networks** को
**Yes** पर सेट करें, वरना हर reboot के बाद कमाई ऐप तब तक बंद रहते हैं जब तक वर्कर
उन्हें वापस नहीं ले जाता।

proxy से पहले का इंस्टॉल अपने वर्कर को सीधे socket पर ही रखता है, क्योंकि
Community Applications किसी इंस्टॉल किए हुए कंटेनर को कभी नहीं बदलता। इसे ले जाने के लिए:

1. `cashpilot-worker` बंद करें।
2. पुराने वर्कर ने जो बनाया है उस पर label लगाएँ, ताकि वर्कर proxy के पीछे से भी
   उसे संभाल सके। यह सीधे socket के साथ एक बार चलता है और बंद हो जाता है:

   `X.Y.Z` की जगह मौजूदा वर्कर टेम्पलेट में दिया गया वर्ज़न लिखें।

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
   ```

   यह जिस भी volume को ले जाता है, उसकी एक कॉपी `<volume>-pre-isolation` के रूप में रखता है।
   जाँचें कि यह सफल हुआ: इसके ठीक बाद `echo $?` को `0` प्रिंट करना चाहिए। अगर यह
   कुछ और प्रिंट करे, तो आदेश का आउटपुट पढ़ें, कारण ठीक करें और वही
   आदेश फिर से चलाएँ। हर चरण `cashpilot-migrate`
   फ़ोल्डर में दर्ज होता है, इसलिए दोबारा चलाने पर विफल रन का शुरू किया काम पूरा हो जाता है। जब तक
   आदेश `0` के साथ बंद न हो, proxy इंस्टॉल न करें।

   फिर इसके आउटपुट की आख़िरी पंक्ति पढ़ें। *Migration complete* का मतलब है कि
   वर्कर proxy के पीछे से सब कुछ संभाल सकता है। *Migration done, with N
   thing(s) left as they were* का मतलब है कि आदेश को कुछ ऐसा मिला जिसे वह
   ले नहीं जा सका, जैसे कोई volume या नेटवर्क जिसे कोई ऐसा कंटेनर भी इस्तेमाल करता है जिसे वर्कर ने
   डिप्लॉय नहीं किया। उसके ऊपर की पंक्तियाँ हर एक का नाम और उसे मुक्त करने वाला आदेश
   बताती हैं। वे आदेश और फिर migration दोबारा चलाएँ, जब तक आख़िरी पंक्ति
   *Migration complete* न कहे। जिस चीज़ को आप जैसा है वैसा छोड़ देते हैं, वह काम करती रहती है, पर
   वर्कर उसे proxy के पीछे से संभाल नहीं सकता।
3. ऊपर बताए अनुसार `cashpilot-socket-proxy` इंस्टॉल करें।
4. `cashpilot-worker` को edit करें: **Docker Socket** path हटाएँ, और मौजूदा
   टेम्पलेट से **Filtered socket** path, `DOCKER_HOST`, fingerprint और
   `--label cashpilot.deployed-by=worker` extra parameter जोड़ें। या कंटेनर हटाकर
   उसी **Data** फ़ोल्डर के साथ टेम्पलेट फिर से इंस्टॉल करें।
   **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) में वही `X.Y.Z` वर्ज़न सेट करें जिसका इस्तेमाल नीति के लिए किया था।
   डैशबोर्ड के **Repository** को `drumsergio/cashpilot:X.Y.Z` पर सेट करें।

https://github.com/GeiserX/CashPilot/tree/main/unraid के टेम्पलेट डैशबोर्ड और वर्कर को किसी खास रिलीज़ पर पिन करते हैं। इंस्टॉल किए गए कंटेनर अपने इमेज टैग रखते हैं। अपग्रेड के लिए पहले वर्कर रोकें और मौजूदा प्रॉक्सी टेम्पलेट से लक्षित वर्कर वर्ज़न का नीति आदेश लें।

1. policy वाला आदेश फिर से चलाएँ। यह नया candidate लिखने से पहले पिछले रन का कोई भी
   candidate हटा देता है। अगर आदेश विफल हो, तो यहीं रुक जाएँ।
2. दोनों फ़ाइलों की तुलना करें और पढ़ें कि क्या बदलता है:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. diff की समीक्षा करने के बाद, नई फ़ाइल को उसकी जगह पर ले जाने के लिए यह आदेश
   अलग से चलाएँ।

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   नीति लागू करने के बाद `cashpilot-socket-proxy` को फिर से शुरू करें। वर्कर के एक ही संपादन में **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) को लक्षित वर्ज़न पर और **Proxy policy fingerprint** को नए फ़िंगरप्रिंट पर सेट करें। डैशबोर्ड के **Repository** (`drumsergio/cashpilot:X.Y.Z`) में भी वही वर्ज़न सेट करें।

### TrueNAS SCALE { #truenas-scale }

CashPilot TrueNAS की **community** train में है। Apps खोलें, फिर Discover Apps,
और **CashPilot** खोजें।

ऐप की परिभाषा
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot पर रखी जाती है और
एक सटीक इमेज digest पिन करती है। TrueNAS के अपने bots इसे नए रिलीज़ पर ले जाते हैं, इसलिए यह
सबसे नए CashPilot से कुछ रिलीज़ पीछे हो सकती है।

### Umbrel { #umbrel }

umbrelOS में GeiserX community ऐप स्टोर जोड़ें: App Store खोलें, **⋯** मेन्यू पर
क्लिक करें, **Community App Stores** चुनें, और यह पेस्ट करें:
https://github.com/GeiserX/umbrel-app-store

फिर उस स्टोर से CashPilot इंस्टॉल करें। यह Umbrel के ऐप गेटवे के ज़रिए केवल डैशबोर्ड
इंस्टॉल करता है। पहली बार खोलते समय Umbrel का दिखाया पासवर्ड CashPilot सेटअप टोकन
के रूप में इस्तेमाल करें। फिर CashPilot स्वामी का अपना पासवर्ड चुनें। कमाई ऐप चलाने के लिए
फ़्लीट पेज से अलग Linux मशीन या वर्चुअल मशीन पर किसी वर्कर को जोड़ें।

## समीक्षा की प्रतीक्षा में { #waiting-for-review }

### CasaOS { #casaos }

CasaOS ऐप स्टोर में एक pull request खुला है:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

जब तक वह merge नहीं होता, इसे custom app के रूप में इंस्टॉल करें: CasaOS में App Store चुनें,
फिर Custom Install, फिर Import, और इसकी सामग्री पेस्ट करें:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

इसके लिए CasaOS 0.4.5 या नया चाहिए: उस रिलीज़ से इसका ऐप मैनेजर
Docker Compose 2.23 पर बना है, जो फ़ाइल से socket proxy की policy पढ़ता है।
पुराने संस्करण उसे छोड़ देते हैं, और तब वर्कर Docker तक नहीं पहुँच पाता।

वह फ़ाइल एक सटीक रिलीज़ पिन करती है। उसे import करने से पहले दोनों इमेज टैग
(`drumsergio/cashpilot` और `drumsergio/cashpilot-worker`) को
https://github.com/GeiserX/CashPilot/releases के सबसे नए रिलीज़ पर सेट करें। फ़ाइल में
proxy policy `main` का पालन करती है; अगर वर्कर का स्थिति पेज कहे कि उसकी policy
पुरानी है, तो फ़ाइल फिर से import करें।

## तैयार, अभी जमा नहीं किया गया { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

पैकेज
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
में तैयार है, पर अभी Runtipi ऐप स्टोर में नहीं है। इसे अभी इस्तेमाल करने के लिए, Runtipi में
**Settings**, **App stores** के अंतर्गत GeiserX ऐप स्टोर जोड़ें:
https://github.com/GeiserX/runtipi-appstore

इसका CashPilot ऐप वही socket proxy इंस्टॉल करता है। यह अपने पुराने संस्करणों के सेवा नाम
और डेटा फ़ोल्डर बनाए रखता है, इसलिए अपडेट उन्हें उसी जगह बदल देता है।

## अन्य सिस्टम { #other-systems }

किसी भी दूसरे सिस्टम के लिए रिपॉज़िटरी की `docker-compose.yml` इस्तेमाल करें, जैसा
[शुरुआत करें](getting-started.md) में बताया गया है।
