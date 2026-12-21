---
source_hash: 66d4fbfd102f
---
# ऐप स्टोर { #app-stores }

आप कई होम-सर्वर सिस्टम के ऐप स्टोर से CashPilotClub इंस्टॉल कर सकते हैं।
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

Apps टैब में **CashPilotClub** खोजें और तीन टेम्पलेट इंस्टॉल करें:
`cashpilot` (डैशबोर्ड), `cashpilot-socket-proxy` और `cashpilot-worker`।

1. `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`) इंस्टॉल करें। यह अकेला कंटेनर है जो `/var/run/docker.sock` को केवल-पढ़ने के लिए माउंट करता है। इसका कोई नेटवर्क नहीं है, और sockguard नीति व उसका डाइजेस्ट इमेज में ही शामिल हैं।
2. `cashpilot` इंस्टॉल करें, फिर `cashpilot-worker`। दोनों पर एक ही `CASHPILOT_API_KEY` सेट करें। worker और प्रॉक्सी होस्ट फ़ोल्डर `/var/run/cashpilot-docker` साझा करते हैं, जहाँ प्रॉक्सी फ़िल्टर किया गया सॉकेट देता है और `policy.digest` लिखता है।

वर्कर डिफ़ॉल्ट रूप से अपने कमाई ऐप को आपके LAN से अलग सुरक्षा घेरे में रखता है (**LAN isolation**
`auto` है)। **Settings**, **Docker**, **Preserve user defined networks** को
**Yes** पर सेट करें, वरना हर reboot के बाद कमाई ऐप तब तक बंद रहते हैं जब तक वर्कर
उन्हें वापस नहीं ले जाता।

proxy से पहले का इंस्टॉल अपने वर्कर को सीधे socket पर ही रखता है, क्योंकि
Community Applications किसी इंस्टॉल किए हुए कंटेनर को कभी नहीं बदलता। इसे ले जाने के लिए:

1. `cashpilot-worker` बंद करें।
2. पुराने वर्कर ने जो बनाया है उस पर label लगाएँ, ताकि वर्कर proxy के पीछे से भी
   उसे संभाल सके। यह सीधे socket के साथ एक बार चलता है और बंद हो जाता है:

   यह चरण 3.x का माइग्रेटर चलाता है, इसलिए यह वर्कर टैग `3` (नवीनतम 3.x रिलीज़) का उपयोग करता है। 4.x वर्कर इमेज में यह नहीं है।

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

https://github.com/GeiserX/CashPilot/tree/main/unraid पर मौजूद टेम्पलेट डैशबोर्ड, सॉकेट प्रॉक्सी और worker को एक सटीक रिलीज़ पर पिन करते हैं। इंस्टॉल किए गए कंटेनर अपने सहेजे गए इमेज टैग रखते हैं। अपग्रेड करने के लिए:

1. `cashpilot-worker` रोकें।
2. `cashpilot-socket-proxy` संपादित करें, **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) को लक्ष्य संस्करण पर सेट करें, फिर **Apply** पर क्लिक करें। अगर आप 3.x से अपग्रेड कर रहे हैं, तो **Post Arguments** (`serve --config /config/sockguard.yaml`) भी खाली करें और अब अनुपयोगी `/config` **Policy** पाथ हटाएँ। चरण UPGRADING.md में हैं: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. `cashpilot-worker` संपादित करें, **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) को उसी संस्करण पर सेट करें, फिर **Apply** पर क्लिक करें।
4. डैशबोर्ड का **Repository** (`drumsergio/cashpilot:X.Y.Z`) उसी संस्करण पर सेट करें और **Apply** पर क्लिक करें।

### TrueNAS SCALE { #truenas-scale }

CashPilotClub TrueNAS की **community** train में है। Apps खोलें, फिर Discover Apps,
और **CashPilotClub** खोजें।

ऐप की परिभाषा
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot पर रखी जाती है और
एक सटीक इमेज digest पिन करती है। TrueNAS के अपने bots इसे नए रिलीज़ पर ले जाते हैं, इसलिए यह
सबसे नए CashPilotClub से कुछ रिलीज़ पीछे हो सकती है।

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

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Umbrel का CashPilotClub पैकेज Umbrel के ऐप गेटवे से डैशबोर्ड इंस्टॉल करता है। पहली बार खोलते समय Umbrel का दिखाया पासवर्ड CashPilotClub सेटअप टोकन के रूप में इस्तेमाल करें। CashPilotClub मालिक का अपना पासवर्ड चुनें। सेवाएँ चलाने के लिए फ़्लीट पेज से अलग Linux मशीन या वर्चुअल मशीन के वर्कर को जोड़ें।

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
