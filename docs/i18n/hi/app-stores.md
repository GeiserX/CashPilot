---
source_hash: 0aca8b8904ef
---
# ऐप स्टोर { #app-stores }

आप कई होम-सर्वर सिस्टम के ऐप स्टोर से CashPilotClub इंस्टॉल कर सकते हैं।
स्थानीय वर्कर वाले पैकेज डैशबोर्ड (`drumsergio/cashpilot`) और वर्कर
(`drumsergio/cashpilot-worker`) इंस्टॉल करते हैं। वर्कर सेवा कंटेनरों को शुरू और बंद
करता है। Unraid टेम्पलेट, Umbrel ऐप और CasaOS व Runtipi पैकेज भी
`docker-compose.yml` से Docker socket proxy इंस्टॉल करते हैं, इसलिए उनका वर्कर
कभी सीधा Docker socket नहीं रखता। TrueNAS ऐप, Cosmos लिस्टिंग और
CasaOS ऐप स्टोर के खुले pull request वाला पैकेज अब भी Docker
socket को सीधे वर्कर में माउंट करते हैं।

आप कोई भी स्टोर इस्तेमाल करें, डैशबोर्ड को अपने LAN या VPN पर ही रखें। यह वर्कर को
आदेश दे सकता है, और वर्कर होस्ट पर Docker चलाता है। जहाँ वर्कर खुद
socket रखता है, वहाँ यह होस्ट पर root के बराबर है।

## आज उपलब्ध { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid के लिए लाइसेंस चाहिए। अगर आपके पास अभी लाइसेंस नहीं है, तो आप इसे हमारे [रेफ़रल लिंक](https://unraid.net/pricing?via=b4de8c) से ख़रीद सकते हैं। रेफ़रल लिंक: CashPilotClub को कमीशन मिल सकता है। इससे आपको कोई अतिरिक्त ख़र्च नहीं होगा।

Apps टैब में **CashPilot** खोजें और तीन टेम्पलेट इंस्टॉल करें:
`cashpilot` (डैशबोर्ड), `cashpilot-socket-proxy` और `cashpilot-worker`।

1. `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`) इंस्टॉल करें। यह अकेला कंटेनर है जो `/var/run/docker.sock` को केवल-पढ़ने के लिए माउंट करता है। इसका कोई नेटवर्क नहीं है, और sockguard नीति व उसका डाइजेस्ट इमेज में ही शामिल हैं।
2. `cashpilot` इंस्टॉल करें, फिर `cashpilot-worker`। दोनों पर एक ही `CASHPILOT_API_KEY` सेट करें। वर्कर और प्रॉक्सी होस्ट फ़ोल्डर `/var/run/cashpilot-docker` साझा करते हैं, जहाँ प्रॉक्सी फ़िल्टर किया गया सॉकेट देता है और `policy.digest` लिखता है।

नए इंस्टॉल पर वर्कर डिफ़ॉल्ट रूप से अपने कमाई ऐप को आपके LAN से अलग सुरक्षा घेरे में रखता है (**LAN isolation**
`auto` है)। **Settings**, **Docker**, **Preserve user defined networks** को
**Yes** पर सेट करें, वरना हर reboot के बाद कमाई ऐप तब तक बंद रहते हैं जब तक वर्कर
उन्हें वापस नहीं ले जाता।

proxy से पहले का इंस्टॉल अपने वर्कर को सीधे socket पर ही रखता है, क्योंकि
Community Applications किसी इंस्टॉल किए हुए कंटेनर को कभी नहीं बदलता। इसे ले जाने के लिए:

1. `cashpilot-worker` बंद करें।
2. पुराने वर्कर ने जो बनाया है उस पर label लगाएँ, ताकि वर्कर proxy के पीछे से भी
   उसे संभाल सके। यह सीधे socket के साथ एक बार चलता है और बंद हो जाता है:

   यह उदाहरण अपग्रेड से पहले के माइग्रेशन के लिए 3.x वर्कर का उपयोग करता है।
   4.0 वर्कर भी यह माइग्रेशन चलाता है। उसका `python -m app.owner_migrate`
   आदेश `cashpilot migrate-owners` को कॉल करता है।

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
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
4. `cashpilot-worker` संपादित करें: **Docker Socket** पाथ हटाएँ, और मौजूदा टेम्पलेट से **Filtered socket** पाथ, `DOCKER_HOST` और अतिरिक्त पैरामीटर `--label cashpilot.deployed-by=worker` जोड़ें। या कंटेनर हटाकर उसी **Data** फ़ोल्डर के साथ टेम्पलेट फिर से इंस्टॉल करें। **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) को प्रॉक्सी वाले उसी `X.Y.Z` संस्करण पर सेट करें। डैशबोर्ड का **Repository** `drumsergio/cashpilot:X.Y.Z` पर सेट करें।

https://github.com/GeiserX/CashPilot/tree/main/unraid पर मौजूद टेम्पलेट डैशबोर्ड, सॉकेट प्रॉक्सी और वर्कर को एक सटीक रिलीज़ पर पिन करते हैं। इंस्टॉल किए गए कंटेनर अपने सहेजे गए इमेज टैग रखते हैं। अपग्रेड करने के लिए:

1. पहले बैकअप लें। [कुछ भी बदलने से पहले बैकअप लें](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything) का पालन करें। स्वचालित बैकअप उसी डिस्क पर होता है जिस पर डेटा है, इसलिए वह इस बैकअप की जगह नहीं लेता। Unraid पर डैशबोर्ड कंटेनर का नाम `cashpilot` है: जहाँ बैकअप के किसी आदेश में `cashpilot-ui` हो, वहाँ `cashpilot` लिखें। जहाँ किसी चरण में `docker compose stop` का उपयोग हो, वहाँ उसके बजाय **Docker** पेज पर कंटेनर बंद करें।
2. `cashpilot-worker` रोकें।
3. डैशबोर्ड का **Repository** (`drumsergio/cashpilot:X.Y.Z`) लक्ष्य संस्करण पर सेट करें और **Apply** पर क्लिक करें।
4. `cashpilot-socket-proxy` संपादित करें, **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) को लक्ष्य संस्करण पर सेट करें, फिर **Apply** पर क्लिक करें। (अगर आप 3.x से अपग्रेड कर रहे हैं, तो **Post Arguments** `serve --config /config/sockguard.yaml` भी खाली करें और अब अनुपयोगी `/config` **Policy** पाथ हटाएँ; `UPGRADING.md` देखें।)
5. `cashpilot-worker` संपादित करें, **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) को उसी संस्करण पर सेट करें, फिर **Apply** पर क्लिक करें।
6. अगर आपके वर्कर दूसरे होस्ट पर भी हैं, तो बैकअप ने उन्हें भी रोक दिया है। उन्हें अपग्रेड करें और फिर से शुरू करें: [हर वर्कर और उसके सॉकेट प्रॉक्सी को अपग्रेड करें](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy)।

### TrueNAS SCALE { #truenas-scale }

CashPilotClub TrueNAS की **community** train में है। Apps खोलें, फिर Discover Apps,
और **CashPilot** खोजें।

ऐप की परिभाषा
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) पर रखी जाती है और
एक सटीक इमेज digest पिन करती है। TrueNAS के अपने bots इसे नए रिलीज़ पर ले जाते हैं, इसलिए यह
सबसे नए CashPilotClub से कुछ रिलीज़ पीछे हो सकती है।

आज इसका वर्कर Docker socket को सीधे माउंट करता है, बिना किसी socket proxy के।
TrueNAS कैटलॉग ने केवल इस एक ऐप के लिए proxy को अस्वीकार कर दिया
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): वह कैटलॉग के उन सभी ऐप के लिए
एक ही socket proxy डिज़ाइन चाहता है जो Docker socket इस्तेमाल करते हैं। जब तक वह नहीं बनता,
अगर आपको proxy चाहिए तो Docker Compose से इंस्टॉल करें
([शुरुआत करें](getting-started.md))।

### Cosmos { #cosmos }

CashPilotClub, Cosmos ServApps मार्केट में **CashPilot** नाम से उपलब्ध है।
इसकी लिस्टिंग मार्केट की अपनी रिपॉज़िटरी में,
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot) पर है,
और आज यह हमारे दूसरे इंस्टॉल से पीछे है:

- यह `drumsergio/cashpilot:latest` और `drumsergio/cashpilot-worker:latest` चलाती है,
  इसलिए इंस्टॉल को वही build मिलता है जिसकी ओर वे टैग उस समय इशारा करते हैं।
- यह `/var/run/docker.sock` को सीधे वर्कर में माउंट करती है, बिना किसी socket
  proxy के। वहाँ वर्कर के पास होस्ट पर root होता है।

socket proxy जोड़ने और इमेज टैग पिन करने वाला एक pull request समीक्षा की प्रतीक्षा में
है ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357))।
जब तक वह merge नहीं होता, इसके बजाय Docker Compose से इंस्टॉल करें
([शुरुआत करें](getting-started.md))।

### Umbrel { #umbrel }

umbrelOS में GeiserX का community app store जोड़ें: App Store खोलें, **⋯** मेनू पर
क्लिक करें, **Community App Stores** चुनें, और यह पेस्ट करें:
https://github.com/GeiserX/umbrel-app-store

फिर उस स्टोर से CashPilotClub इंस्टॉल करें। यह डैशबोर्ड, Docker
socket proxy और `umbrel` नाम का एक वर्कर इंस्टॉल करता है, ताकि आप Umbrel पर ही
कमाई ऐप डिप्लॉय कर सकें। केवल proxy ही umbrelOS का Docker socket माउंट करता है, वह भी केवल-पढ़ने के लिए, और
कमाई ऐप आपके LAN और Umbrel से अलग सुरक्षा घेरे में रहते हैं। Umbrel ऐप के साथ ही
वर्कर को भी अपडेट करता है। दूसरी मशीनों के वर्कर फ़्लीट पेज से
जुड़ सकते हैं।

पहली बार खोलते समय Umbrel का दिखाया पासवर्ड CashPilotClub सेटअप टोकन के रूप में इस्तेमाल करें। फिर CashPilotClub स्वामी का अपना पासवर्ड चुनें।

ऐप अनइंस्टॉल करने से पहले डैशबोर्ड से हर कमाई ऐप हटाएँ।
umbrelOS ऐप को अनइंस्टॉल करते समय ऐसा कोई चरण नहीं चलाता जो कमाई ऐप हटा सके, इसलिए
वे उस वर्कर के बिना चलते रहेंगे जो उनका सुरक्षा घेरा बनाए रखता है।
[CashPilotClub को पूरी तरह हटाना](uninstall.md#umbrel) बचे हुए कमाई ऐप हटा देता है।

## समीक्षा की प्रतीक्षा में { #waiting-for-review }

### CasaOS { #casaos }

CasaOS ऐप स्टोर में एक pull request खुला है:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

जब तक वह merge नहीं होता, इसे custom app के रूप में इंस्टॉल करें: CasaOS में App Store चुनें,
फिर Custom Install, फिर Import, और इसकी सामग्री पेस्ट करें:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 या नया इस्तेमाल करें।

यह फ़ाइल डैशबोर्ड, socket proxy और वर्कर को एक ही सटीक
रिलीज़ पर पिन करती है। तीनों टैग एक समान रखें। proxy इमेज में उस वर्कर की
policy शामिल है।

## तैयार, अभी जमा नहीं किया गया { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

पैकेज
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
में तैयार है, पर अभी Runtipi ऐप स्टोर में नहीं है। इसे अभी इस्तेमाल करने के लिए, Runtipi में
**Settings**, **App stores** के अंतर्गत GeiserX ऐप स्टोर जोड़ें:
https://github.com/GeiserX/runtipi-appstore

इसका CashPilotClub ऐप वही socket proxy इंस्टॉल करता है। यह अपने पुराने संस्करणों के सेवा नाम
और डेटा फ़ोल्डर बनाए रखता है, इसलिए अपडेट उन्हें उसी जगह बदल देता है।

## अन्य सिस्टम { #other-systems }

किसी भी दूसरे सिस्टम के लिए रिपॉज़िटरी की `docker-compose.yml` इस्तेमाल करें, जैसा
[शुरुआत करें](getting-started.md) में बताया गया है।
