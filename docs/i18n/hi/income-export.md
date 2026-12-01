---
source_hash: cf77aa2d2ca9
---
# टैक्स के लिए आय का export { #income-export-for-taxes }

**Payouts** (भुगतान) खोलें, **Income for taxes** (टैक्स के लिए आय) खोजें, और एक तारीख़ सीमा, एक मुद्रा और एक फ़ॉर्मेट चुनें। **This year** (इस साल) आज तक चलता है, और **Last year** (पिछले साल) पिछले कैलेंडर वर्ष को कवर करता है। आज तक का उपलब्ध इतिहास export करने के लिए तारीख़ें खाली छोड़ दें। CashPilot UTC तारीख़ें इस्तेमाल करता है और सीमा के दोनों सिरे शामिल करता है।

**Format** (फ़ॉर्मेट) में तीन विकल्प हैं:

- **CashPilot CSV (all rows)** (सभी पंक्तियाँ)। हर अर्जित, उपार्जित और भुगतान वाली पंक्ति, नीचे दिए कॉलमों के साथ।
- **Koinly universal: payouts (cash basis)** (भुगतान, नकद आधार)। एक फ़ाइल जिसे Koinly बिना बदलाव के import करता है। इसमें हर पुष्ट भुगतान के लिए एक पंक्ति होती है। देखें [Koinly फ़ाइल](#koinly-file)।
- **Koinly universal: earnings (accrual basis)** (कमाई, उपार्जन आधार)। वही Koinly फ़ॉर्मेट, जिसमें अर्जित और उपार्जित आय हर ख़त्म हो चुके UTC महीने के हिसाब से जोड़ी जाती है।

यह export टैक्स सलाह नहीं है। यह वही दर्ज करता है जो CashPilot ने देखा। आप जहाँ फ़ाइल करते हैं, वहाँ के टैक्स नियम तय करते हैं कि आपको क्या और कब रिपोर्ट करना है।

CashPilot कमाई की रीडिंग दर्ज होने के 400 दिन बाद हटा देता है। यह हर सेवा की आख़िरी पुरानी रीडिंग रखता है, ताकि यह अगली बढ़ोतरी माप सके। CSV बचे हुए इतिहास का इस्तेमाल करता है, इसलिए किसी पिछले वर्ष में उसकी अर्जित या उपार्जित आय का केवल एक हिस्सा हो सकता है।

## सालाना रिमाइंडर { #the-yearly-reminder }

1 दिसंबर से 31 जनवरी तक, CashPilot स्वामियों को export डाउनलोड करने की याद दिलाता है। यह डैशबोर्ड की घंटी में दिखता है, export और इस पेज के लिंक के साथ। आपके सूचना चैनलों को यह दिसंबर में एक बार और जनवरी में एक बार मिलता है, दूसरे रिमाइंडरों की तरह 09:00 से 21:00 के बीच। यह केवल तब दिखता है जब इंस्टॉल में उस साल आय हो: शून्य से ऊपर की कोई रीडिंग या कोई पुष्ट भुगतान।

- **दिसंबर में** यह बताता है कि साल ख़त्म होने वाला है। ज़्यादातर देश कैलेंडर वर्ष पर टैक्स लगाते हैं, जिनमें स्पेन भी है।
- **जनवरी में** साल पूरा हो चुका होता है। यह वह आख़िरी महीना भी है जब पूरा साल अभी मौजूद रहता है: रीडिंग 400 दिन बाद हटा दी जाती हैं, इसलिए साल के शुरुआती दिन फ़रवरी की शुरुआत में हटने लगते हैं। फ़ाइलिंग अक्सर बाद में होती है, उदाहरण के लिए स्पेन में अप्रैल से जून तक, इसलिए जनवरी में साल डाउनलोड करें और फ़ाइल संभालकर रखें।

दिसंबर में **Dismiss** (ख़ारिज करें) इसे 1 जनवरी तक छिपा देता है, जब यह पूरे साल के लिए एक बार फिर दिखता है। जनवरी में **Dismiss** (ख़ारिज करें) इसे अगले दिसंबर तक छिपा देता है।

## लेखा आधार चुनें { #choose-an-accounting-basis }

- **नकद आधार।** भुगतान वाली पंक्तियाँ इस्तेमाल करें। वे वह पैसा दर्ज करती हैं जो सेवा ने भुगतान किया। CashPilot केवल पुष्ट भुगतान शामिल करता है।
- **उपार्जन आधार।** अर्जित और उपार्जित पंक्तियाँ इस्तेमाल करें। अर्जित पंक्तियाँ वह क्रेडिट दिखाती हैं जिसकी आप सेवा की शर्तों पर निकासी कर सकते हैं। उपार्जित पंक्तियाँ pool का बिना भुगतान वाला क्रेडिट दिखाती हैं, जिसे pool शायद कभी न चुकाए।

एक ही आय के लिए एक ही आधार इस्तेमाल करें। अर्जित और उपार्जित पंक्तियों में भुगतान वाली पंक्तियाँ जोड़ने से एक ही पैसा दो बार गिना जा सकता है। जाँचें कि आपकी फ़ाइलिंग पर कौन-सा आधार लागू होता है।

## CSV कॉलम { #csv-columns }

| कॉलम | अर्थ |
|---|---|
| date | बाद वाली रीडिंग या भुगतान का UTC दिन। भुगतान आपकी डाली गई तारीख़ या वह दिन इस्तेमाल करता है जब CashPilot ने उसे पहचाना। |
| period_start | इस सेवा और स्रोत की पिछली रीडिंग का UTC दिन। भुगतान के लिए खाली। रीडिंग के बीच अंतर का मतलब है कि राशि पूरे अंतराल को कवर करती है। |
| kind | earned (अर्जित), accrued (उपार्जित) या payout (भुगतान)। |
| service | CashPilot सेवा ID। |
| coin | CashPilot के दर्ज किए अनुसार मुद्रा या टोकन कोड। |
| amount | उस मुद्रा या टोकन में राशि। |
| usd_rate | coin की हर इकाई के लिए अमेरिकी डॉलर की संख्या। |
| usd_value | अमेरिकी डॉलर में आँकी गई राशि। |
| local_currency | export के लिए आपकी चुनी गई fiat मुद्रा। |
| local_rate | हर अमेरिकी डॉलर के लिए आपकी चुनी गई मुद्रा की इकाइयाँ। |
| local_value | आपकी चुनी गई मुद्रा में आँकी गई राशि। |
| method | भुगतान का तरीका, अगर दर्ज हो। |

खाली मूल्यांकन का मतलब है कि दर उपलब्ध नहीं थी। मूल राशि फिर भी मौजूद रहती है। CashPilot कमाई की रीडिंग में Grass points जैसे आंतरिक points छोड़ देता है। हर स्रोत की पहली रीडिंग एक शुरुआती बैलेंस देती है। बाद की पंक्तियाँ बढ़ोतरी दर्ज करती हैं, इसलिए CSV चुनी गई सीमा की सबसे पुरानी रीडिंग के बाद शुरू हो सकता है।

अगर एक से ज़्यादा स्रोत एक ही खाता पढ़ते हैं, तो CSV उस आय को एक से ज़्यादा बार गिन सकता है।

USD दर बाद वाली रीडिंग से या भुगतान के रिकॉर्ड से आती है। जब CashPilot किसी रीडिंग की कीमत बाद में भरता है, तो वह उस दिन 00:00 UTC पर CoinGecko की कीमत इस्तेमाल करता है। USD को आपकी चुनी गई मुद्रा में बदलने के लिए CashPilot पंक्ति के दिन या उससे पहले की सबसे नई ECB संदर्भ दर इस्तेमाल करता है। इसमें सप्ताहांत, छुट्टियाँ और वे दिन आते हैं जब ECB ने अभी अपनी दर प्रकाशित नहीं की है। [Frankfurter की दैनिक दरें](https://frankfurter.dev/v1/)

Frankfurter export के लिए ये मुद्राएँ सूचीबद्ध करता है। [समर्थित मुद्राएँ](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR और ISK।
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD और ZAR।

अगर आपकी मुद्रा उस सूची में नहीं है या Frankfurter उपलब्ध नहीं है, तो USD चुनें।

## Koinly फ़ाइल { #koinly-file }

दोनों Koinly फ़ॉर्मेट Koinly का Universal template इस्तेमाल करते हैं। Koinly कॉलमों को उनके नाम से पढ़ता है। [Koinly Universal template](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

उदाहरण में काल्पनिक राशियाँ हैं।

| कॉलम | CashPilot क्या लिखता है |
|---|---|
| Date | UTC समय, YYYY-MM-DD HH:mm:ss के रूप में। भुगतान अपना दर्ज किया गया समय रखता है। जो भुगतान आपने हाथ से डाला, उसमें 12:00:00 लिखा होता है। मासिक कमाई की पंक्ति अपने महीने का आख़िरी दिन 00:00:00 पर इस्तेमाल करती है। |
| Sent Amount, Sent Currency | खाली। आय एक जमा है, इसलिए केवल Received वाली तरफ़ भरी जाती है। |
| Received Amount, Received Currency | राशि, और coin जैसा CashPilot ने उसे दर्ज किया। |
| Fee Amount, Fee Currency | खाली। CashPilot शुल्क दर्ज नहीं करता। |
| Net Worth Amount, Net Worth Currency | आपकी चुनी गई मुद्रा में मूल्य। अगर वह दर मौजूद नहीं है, तो मूल्य USD में होता है। जब coin की कोई कीमत नहीं थी, तो दोनों खाली रहते हैं, और तब Koinly अपनी कीमत इस्तेमाल करता है। मासिक पंक्ति में मूल्य केवल तब होता है जब उसकी हर रीडिंग का मूल्य एक ही मुद्रा में हो। |
| Tag | माइनिंग सेवाओं के लिए mining, DePIN सेवाओं के लिए reward, और बैंडविड्थ, स्टोरेज और कंप्यूट सेवाओं के लिए other income। Koinly तीनों को आय गिनता है। |
| Description | CashPilot, सेवा ID, और भुगतान का तरीका या वह महीना जिसे पंक्ति कवर करती है, उसके पहले दिन से आख़िरी दिन तक। |
| TxHash | खाली। CashPilot transaction hash दर्ज नहीं करता। |

Koinly टैक्स रिपोर्ट की कीमत एक टैक्स वर्ष में transactions की संख्या से तय करता है: 100, 1,000, 3,000 या 10,000 तक। [Koinly tax plans](https://support.koinly.io/en/articles/9856841-tax-plans) कमाई की रीडिंग हर सेवा के लिए लगभग दिन में एक बार आती हैं, इसलिए हर रीडिंग के लिए एक पंक्ति से 10 सेवाओं की साल में लगभग 3,650 पंक्तियाँ बनती हैं। इसी कारण, उपार्जन फ़ाइल में हर महीने, सेवा, coin और kind के लिए एक पंक्ति होती है: 10 सेवाओं के लिए साल में लगभग 120 पंक्तियाँ। CashPilot किसी रीडिंग को महीने में जोड़ने से पहले उसे उसके अपने दिन का मूल्य देता है। इसलिए जब हर रीडिंग का मूल्य हो, तो महीने का कुल मूल्य वही होता है जो CashPilot CSV में है। इसकी क़ीमत तारीख़ है: Koinly को coins महीने के आख़िरी दिन आते दिखते हैं। अगर आपको हर प्राप्ति उसके अपने दिन पर रिपोर्ट करनी है, तो CashPilot CSV इस्तेमाल करें।

उपार्जन फ़ाइल में केवल पूरे, ख़त्म हो चुके UTC महीने होते हैं, इसलिए import करने के बाद महीने की पंक्ति आम तौर पर वैसी ही रहती है:

- सीमा महीने के किनारों पर खिसक जाती है। शुरुआत पीछे खिसककर अपने महीने की 1 तारीख़ पर जाती है, और अंत आगे खिसककर अपने महीने के आख़िरी दिन पर जाता है।
- मौजूदा महीना उसके ख़त्म होने तक छोड़ दिया जाता है, क्योंकि आज की रीडिंग अभी भी बदलती है। उसे जोड़ने के लिए महीना ख़त्म होने के बाद फिर से export करें।
- कोई महीना तब भी छोड़ दिया जाता है जब 400 दिन बाद हटाने का नियम उसकी किसी रीडिंग को हटा सकता है। **Income for taxes** (टैक्स के लिए आय) डाउनलोड से पहले दिखाता है कि फ़ाइल में कौन-से महीने हैं।
- बाद का export हर पंक्ति की तारीख़, coin और राशि दोहराता है, इसलिए Koinly उसे duplicate मानकर छोड़ देता है। [Koinly duplicate detection](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) खाली Net Worth को बाद में मूल्य मिल सकता है, जब CashPilot कोई छूटी हुई कीमत भरता है। Koinly वह पंक्ति रखता है जो आपने पहले import की।
- ख़त्म हो चुका महीना भी बदल सकता है। जब आप CashPilot Desktop को pair करते हैं, तो वह पहले की रीडिंग भेजता है, और CashPilot बाद में कोई छूटी हुई कीमत भर सकता है। किसी client को pair करने के बाद, या जब किसी महीने का कुल Koinly से अलग हो, पहले नया export डाउनलोड करें और पुष्टि करें कि उसमें अब भी वह महीना है (retention अवधि से पुराने महीने छोड़ दिए जाते हैं)। फिर नई फ़ाइल import करने से पहले Koinly में उस महीने की CashPilot पंक्तियाँ स्थायी रूप से हटाएँ। सामान्य delete पंक्ति को केवल काट देता है। तब Koinly नई फ़ाइल की वही पंक्ति duplicate मानकर छोड़ देता है, और वह आय गायब हो जाती है। [Koinly: deleting and permanently deleting transactions](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

अगर सीमा में कोई ख़त्म हो चुका महीना नहीं है, तो CashPilot export से इनकार करता है और कारण बताता है।

नकद फ़ाइल में हर पुष्ट भुगतान के लिए एक पंक्ति होती है। भुगतान आम तौर पर रीडिंग से बहुत कम होते हैं, इसलिए नकद आधार transactions की संख्या सबसे कम रखता है। अगर आपकी फ़ाइलिंग इसकी अनुमति देती है, तो इसे इस्तेमाल करें।

अगर आप कोई ऐसा भुगतान हटाते हैं जिसे आप पहले ही import कर चुके हैं और फिर उसे दोबारा जोड़ते हैं, तो अगर उसकी तारीख़, समय, coin और राशि नहीं बदले हैं, Koinly में मूल पंक्ति रखें या पुनर्स्थापित करें। पुरानी पंक्ति केवल तब हटाएँ जब नई पंक्ति का समय या मूल्य अलग हो, ताकि Koinly दोनों पंक्तियाँ न रखे या एक जैसी नई पंक्ति को duplicate मानकर न छोड़े।

हर Koinly फ़ाइल में केवल एक आधार होता है, इसलिए एक import एक ही पैसे को दो बार नहीं गिन सकता। दोनों फ़ाइलें एक ही Koinly खाते में import न करें। अगर Koinly पहले से उस वॉलेट को sync करता है जिसमें भुगतान आता है, तो उस सेवा के लिए नकद फ़ाइल छोड़ दें: Koinly के पास वह जमा पहले से है। इसके बजाय Koinly में उस जमा को tag करें।

Koinly किसी fiat जमा पर tag से इनकार कर सकता है, जैसे PayPal पर USD भुगतान। तब वह उस पंक्ति को आय नहीं गिनता। Koinly की आय रिपोर्ट जाँचें, और अगर Koinly fiat आय छोड़ देता है, तो उसे CashPilot CSV से लें।

फ़ाइल को किसी Koinly वॉलेट में custom CSV फ़ाइल के रूप में import करें। अभी तक Koinly खाता नहीं है? आप CashPilot के [रेफ़रल लिंक](https://koinly.io/?via=FFF185D5) से साइन अप कर सकते हैं (इससे आपको कोई ख़र्च नहीं होता; paid plans पर Koinly प्रोजेक्ट को कमीशन देता है) या सीधे [koinly.io](https://koinly.io) पर जा सकते हैं।

## किसी दूसरे टूल में import करें { #import-into-another-tool }

import करने से पहले CSV को टूल के फ़ॉर्मेट में बदलें। पहले अपने लेखा आधार की पंक्तियाँ चुनें। उस वॉलेट की भुगतान वाली पंक्तियाँ छोड़ दें जिसे टूल पहले से sync करता है।

### rotki { #rotki }

इन headers के साथ Generic Events इस्तेमाल करें।

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Type को Income और Location को external पर सेट करें। जब ये प्रकार किसी घटना का वर्णन करते हों, तो rotki Deposit, Withdrawal, Loss, Spend और Staking भी स्वीकार करता है। coin को Currency से, amount को Amount से और service को Description से मिलाएँ। जहाँ rotki का asset identifier coin कोड से अलग हो, वहाँ उसे इस्तेमाल करें। date को मिलीसेकंड में UTC Unix timestamp में बदलें। दोनों fee फ़ील्ड खाली छोड़ दें। [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

**Format** (फ़ॉर्मेट) में कोई Koinly फ़ॉर्मेट चुनें। देखें [Koinly फ़ाइल](#koinly-file)। इसके बजाय CashPilot CSV को हाथ से मिलाने के लिए, Universal template के ज़रूरी कॉलम इस्तेमाल करें।

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Date को UTC में YYYY-MM-DD HH:mm:ss फ़ॉर्मेट में लिखें। Received Amount को amount से और Received Currency को coin से सेट करें। दोनों Sent फ़ील्ड खाली छोड़ दें। ज्ञात मानों के लिए local_value और local_currency को वैकल्पिक Net Worth Amount और Net Worth Currency से मिलाएँ। जहाँ उचित हो, mining या reward के लिए Tag कॉलम इस्तेमाल करें। Description और TxHash वैकल्पिक हैं। [Koinly Universal template](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

अभी तक Koinly खाता नहीं है? आप CashPilot के [रेफ़रल लिंक](https://koinly.io/?via=FFF185D5) से साइन अप कर सकते हैं (इससे आपको कोई ख़र्च नहीं होता; paid plans पर Koinly प्रोजेक्ट को कमीशन देता है) या सीधे [koinly.io](https://koinly.io) पर जा सकते हैं।

### CoinTracking { #cointracking }

आय की पंक्तियों को CoinTracking के सामान्य CSV फ़ॉर्मेट में बदलें। Custom Importer को दोनों तरफ़ trade फ़ील्ड चाहिए, और आय की पंक्ति में केवल buy वाली तरफ़ होती है। [CoinTracking Custom Importer की ज़रूरतें](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

जैसा उचित हो, Type को Income या Mining पर सेट करें। amount को Buy Amount से, coin को Buy Currency से और service को Comment से मिलाएँ। Sell फ़ील्ड खाली छोड़ दें। Date को DD.MM.YYYY HH:MM:SS फ़ॉर्मेट में लिखें। export UTC दिन देता है, इसलिए समय के लिए 00:00:00 इस्तेमाल करें। अपने खाते की भाषा के type लेबल इस्तेमाल करें। [CoinTracking का सामान्य CSV फ़ॉर्मेट](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

अभी तक CoinTracking खाता नहीं है? यह साइन अप लिंक आपको हर paid plan पर 10% छूट देता है: https://cointracking.info?ref=G962413। यह एक रेफ़रल लिंक है। आप जो भुगतान करते हैं, उसका 20% CoinTracking CashPilot प्रोजेक्ट को देता है, और इससे आपको ज़्यादा ख़र्च नहीं होता।
