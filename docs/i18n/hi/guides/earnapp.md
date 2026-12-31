---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **श्रेणी:** बैंडविड्थ साझा करना | **स्थिति:** सक्रिय
>
> **वेबसाइट:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

!!! danger "EarnApp उस तरीके पर रोक लगाता है जिससे CashPilotClub इसे चलाता है: पहले यह पढ़ें"

    EarnApp के help centre में लिखा है: **"EarnApp को Virtual Machines
    (VMs), Docker containers या hosting services पर इंस्टॉल करना सख्त मनाही है।"** इसमें
    **personal या home servers** और **"business या monetization के उद्देश्य से इस्तेमाल होने वाला कोई भी डिवाइस"**
    को निषिद्ध वातावरण बताया गया है, और कहा गया है कि सज़ा के तौर पर आपका
    **खाता बिना पूर्व सूचना के समाप्त कर दिया जाता है** और सभी **लंबित
    भुगतान रद्द कर दिए जाते हैं**।

    CashPilotClub हर सेवा को Docker कंटेनर के रूप में डिप्लॉय करता है, आम तौर पर home
    server पर। **CashPilotClub से EarnApp डिप्लॉय करने का अर्थ है जानबूझकर यह जोखिम
    स्वीकार करना।** यह गाइड इसलिए रखी गई है ताकि निर्णय पूरी जानकारी के साथ हो, न कि
    जोखिम किसी signup link के पीछे छिप जाए।

    EarnApp अपने installer से सामान्य desktops, laptops, phones और Raspberry Pi का समर्थन करता है।
    अगर आप इससे कमाई करना चाहते हैं, तो यही वह रास्ता है जिससे
    आपका खाता और बैलेंस जोखिम में नहीं पड़ता, और CashPilotClub इसे संभाल नहीं सकता।

## विवरण { #description }

Bright Data का EarnApp आपकी बिना इस्तेमाल वाली बैंडविड्थ बेचकर निष्क्रिय आय दिलाता है। Bright Data दुनिया का सबसे बड़ा proxy network है, जो Fortune 500 कंपनियों के लिए data collection को सक्षम बनाता है।

## कमाई के अनुमान { #earning-estimates }

| मीट्रिक | मान |
|--------|-------|
| न्यूनतम भुगतान | $10 |
| भुगतान की आवृत्ति | अनुरोध पर (auto-redeem उपलब्ध: PayPal न्यूनतम $10, Wise न्यूनतम $10, Amazon न्यूनतम $50) |
| भुगतान के तरीके | PayPal, Amazon गिफ़्ट कार्ड, Wise |

> स्थान पर बहुत निर्भर। US/EU IP पर सबसे ज़्यादा कमाई होती है। कमाई इस्तेमाल हुई बैंडविड्थ के साथ बढ़ती है।

## निकासी { #cashing-out }

auto-redeem एक बार चालू करें और बैलेंस उस तरीके की न्यूनतम सीमा तक पहुँचने पर EarnApp खुद भुगतान करता है: PayPal $10, Wise $10, Amazon $50। PayPal भुगतान Bright Data Ltd. से आते हैं। अक्टूबर 2026 में एक PayPal भुगतान redeem किए गए बैलेंस से लगभग 2% कम आया।

## ज़रूरतें { #requirements }

| ज़रूरत | मान |
|-------------|-------|
| आवासीय IP | हाँ |
| हर खाते पर डिवाइस | 15 |
| न्यूनतम बैंडविड्थ | कोई नहीं |
| GPU ज़रूरी | नहीं |
| न्यूनतम स्टोरेज | कोई नहीं |
| समर्थित प्लेटफ़ॉर्म | Docker, Windows, Macos, Linux, Android |

## सेटअप निर्देश { #setup-instructions }

### 1. खाता बनाएँ { #1-create-an-account }

[EarnApp](https://earnapp.com/i/TSMD9wSm) पर साइन अप करें।

<small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

### 2. node UUID बनाएँ { #2-make-a-node-uuid }

हर डिवाइस को अपनी UUID चाहिए: `sdk-node-` के बाद 32 छोटे अक्षरों वाले hex अक्षर। इससे एक बनाएँ:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

हर मशीन पर नई UUID इस्तेमाल करें। एक ही UUID वाले दो कंटेनर एक डिवाइस गिने जाते हैं।

### 3. CashPilotClub से डिप्लॉय करें { #3-deploy-with-cashpilotclub }

CashPilotClub वेब UI में **Catalog** (कैटलॉग) खोलें और **EarnApp** पंक्ति में **Add** (जोड़ें) पर क्लिक करें, या ऊपर की पट्टी में **+ Add service** (+ सेवा जोड़ें) पर क्लिक करके उसे वहाँ चुनें। UUID को **Node UUID** में पेस्ट करें और **Deploy EarnApp** (EarnApp डिप्लॉय करें) पर क्लिक करें।

### 4. डिवाइस को अपने खाते से लिंक करें { #4-link-the-device-to-your-account }

यह चरण छूटना आसान है, और ऐसा करने पर आपके पैसे का नुकसान होता है। कभी लिंक न किया गया node
फिर भी चलता है और ट्रैफ़िक ले जाता है, पर EarnApp उसकी कमाई डिवाइस को जोड़ता है, आपको
नहीं। आपका बैलेंस नहीं बढ़ता, इसलिए ऐसा लगता है मानो node कुछ नहीं कमा रहा।

डिप्लॉय के बाद CashPilotClub डिप्लॉयमेंट के नतीजे में डिवाइस लिंक दिखाता है।
आप इसे कंटेनर लॉग में भी पा सकते हैं (`docker logs cashpilot-earnapp`)।
proxy वाली कॉपी का अपना UUID होता है और वह `cashpilot-earnapp-p<proxy id>` नाम से चलती है, इसलिए
उसका लिंक उसी कंटेनर के लॉग में है (`docker logs cashpilot-earnapp-p<proxy id>`)।
Docker हर लॉग कंटेनर की शुरुआत से रखता है, इसलिए डिप्लॉयमेंट का नतीजा हट जाने के बाद भी
लिंक वहीं रहता है।
EarnApp में साइन इन रहते हुए हर डिवाइस के लिए लिंक एक बार खोलें। पेज पर
"Device successfully linked" लिखना चाहिए।

जाँचने के लिए EarnApp डैशबोर्ड में **Passive income** (निष्क्रिय आय) खोलें। आपके चलाए हर डिवाइस को
सूची में होना चाहिए। कोई एक न दिखे तो वह अभी लिंक नहीं है। देर से लिंक करना ठीक है: लिंक न होने के दौरान
उसने जो कमाया, लिंक करने पर वह आपके बैलेंस में चला जाता है। हमारा एक node
95 दिन तक बिना लिंक चला, और उसे लिंक करने पर उस पूरे समय की कमाई एक साथ जुड़ गई।

जब भी नई UUID से फिर से डिप्लॉय करें, दोबारा लिंक करें। UUID रखने वाले redeploy में कुछ करने की ज़रूरत नहीं है।

## Docker कॉन्फ़िगरेशन { #docker-configuration }

- **इमेज:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, CashPilotClub की अपनी इमेज
- **प्लेटफ़ॉर्म:** linux/amd64, linux/arm64, linux/arm/v7

इमेज में कोई Bright Data code नहीं है। पहली शुरुआत पर वह Bright Data के CDN से pinned EarnApp build
डाउनलोड करती है, उसका sha256 जाँचती है और उसे `earnapp-data` वॉल्यूम में cache करती है, इसलिए
पहली शुरुआत के लिए वह CDN पहुँच में होना चाहिए। `EARNAPP_UUID` में `sdk-node-` के बाद 32
छोटे अक्षरों वाले hex अक्षर होने चाहिए, जैसा `earnapp showid` छापता है। अगर `earnapp run` बंद हो जाता है, तो
इमेज उसे उसी कंटेनर के अंदर restart करती है और लॉग में ऐसा बताती है: कंटेनर खुद
चलता रहता है। EarnApp कभी memory वापस नहीं देता और अपने ट्रैफ़िक के साथ बढ़ता है, इसलिए इमेज
कंटेनर की memory limit के तीन-चौथाई हिस्से के इस्तेमाल पर `earnapp run` को भी restart करती है: CashPilotClub की तय 256 MB limit में 192 MB
पर। `fazalfarhan01/earnapp:lite` से लाया गया डिवाइस अपनी
UUID और वॉल्यूम रखता है।

pin का एक अपवाद: Bright Data का CDN केवल वही build रखता है जो उसका installer आज देता है।
अगर pinned build हट गया है और वॉल्यूम में कोई cached copy नहीं है, तो इमेज इसके बजाय installer द्वारा नाम दिया build
चलाती है, जिसे केवल CDN की अपनी unsigned `.sha256` फ़ाइल से जाँचा जाता है, और हर शुरुआत पर लॉग करती है
कि उसने ऐसा किया। pinned build की cached copy को हर शुरुआत पर pin से जाँचा जाता है।
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md के Upgrades सेक्शन को देखें।

अगर आपको दूसरी इमेज चाहिए, तो उसे deploy form के **Advanced** (उन्नत) बॉक्स में डालें। `venatum/earnapp`
के लिए केवल `lite` टैग काम करता है: `venatum/earnapp` (`latest`) और `venatum/earnapp:debian`
systemd शुरू करते हैं और उन्हें privileged कंटेनर चाहिए, इसलिए CashPilotClub उन्हें मना कर देता है, जैसे वह
किसी init system शुरू करने वाली हर इमेज को मना करता है।

### एनवायरनमेंट वेरिएबल { #environment-variables }

| वेरिएबल | लेबल | ज़रूरी | गोपनीय | विवरण |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | हाँ | नहीं | आपकी EarnApp node ID: sdk-node- के बाद 32 छोटे अक्षरों वाले hex अक्षर, जैसा 'earnapp showid' छापता है |
