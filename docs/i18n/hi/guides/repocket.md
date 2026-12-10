---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **श्रेणी:** बैंडविड्थ साझा करना | **स्थिति:** सक्रिय
>
> **वेबसाइट:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

## विवरण { #description }

Repocket से आप अपनी बिना इस्तेमाल वाली इंटरनेट बैंडविड्थ साझा करके निष्क्रिय आय कमा सकते हैं। आवासीय IP पर सबसे ज़्यादा कमाई होती है; VPS/डेटा सेंटर IP कम दरों पर स्वीकार किए जाते हैं। Docker कंटेनर आपके खाते के ईमेल और Repocket डैशबोर्ड की API key से प्रमाणित होता है (आपके पासवर्ड से नहीं)।

## कमाई के अनुमान { #earning-estimates }

| मीट्रिक | मान |
|--------|-------|
| मासिक सीमा | $0 - $4 (अनुमान) |
| प्रति | डिवाइस |
| न्यूनतम भुगतान | $4 (पहले भुगतान के बाद $2) |
| भुगतान की आवृत्ति | अनुरोध पर |
| भुगतान के तरीके | गिफ़्ट कार्ड (Tremendous), क्रिप्टो (Polygon पर USDT) |

> आवासीय IP पर कमाई ज़्यादा होती है। VPS/डेटा सेंटर IP स्वीकार किए जाते हैं पर कम दरों पर।

## निकासी { #cashing-out }

Repocket हर खाते के लिए न्यूनतम रकम तय करता है: अक्टूबर 2026 में पहले भुगतान से पहले $4 और उसके बाद $2, जो पहले विज्ञापित $20 से काफ़ी कम है। तरीके: Tremendous (आपके ईमेल पर) या Polygon पर USDT। हर अनुरोध की पुष्टि ईमेल किए गए लिंक से 2 घंटे के भीतर करनी होती है, और एक समय में केवल एक अनुरोध लंबित रह सकता है। अक्टूबर 2026 में Repocket ने Tremendous अनुरोध को "Please, message support" कहकर मना कर दिया, जबकि Polygon पर USDT का अनुरोध पूरा हो गया।

## ज़रूरतें { #requirements }

| ज़रूरत | मान |
|-------------|-------|
| आवासीय IP | हाँ |
| हर खाते पर डिवाइस | Repocket सीमाएँ लगा सकता है। उसकी शर्तों में कोई तय सीमा नहीं है। |
| न्यूनतम बैंडविड्थ | कोई नहीं |
| GPU ज़रूरी | नहीं |
| न्यूनतम स्टोरेज | कोई नहीं |
| समर्थित प्लेटफ़ॉर्म | Docker, Windows, Macos, Linux, Android |

## सेटअप निर्देश { #setup-instructions }

### 1. खाता बनाएँ { #1-create-an-account }

[Repocket](https://link.repocket.com/b1zM) पर साइन अप करें।

<small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

### 2. अपनी API key पाएँ { #2-get-your-api-key }

साइन इन करें और [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) खोलें। **Use this API key with Docker** के नीचे दिखाई देने वाली **API key** कॉपी करें। Docker कंटेनर प्रमाणीकरण के लिए आपके खाते के पासवर्ड के बजाय इसी API key का उपयोग करता है।

### 3. CashPilotClub से डिप्लॉय करें { #3-deploy-with-cashpilot }

CashPilotClub वेब UI में **Catalog** (कैटलॉग) खोलें और **Repocket** पंक्ति में **Add** (जोड़ें) पर क्लिक करें, या ऊपर की पट्टी में **+ Add service** (+ सेवा जोड़ें) पर क्लिक करके उसे वहाँ चुनें। अपने खाते का ईमेल और API key डालें, फिर **Deploy Repocket** (Repocket डिप्लॉय करें) पर क्लिक करें। key एक version 4 UUID है: आठ hex अक्षर, फिर चार-चार अक्षरों के तीन समूह, फिर बारह, जो hyphens से अलग हैं। CashPilotClub वर्कर से संपर्क करने से पहले बाकी सब मना कर देता है, इसलिए गलती से पेस्ट किया पासवर्ड कभी कंटेनर तक नहीं पहुँचता। **Settings → Earnings collection** (सेटिंग्स → कमाई संग्रह) में कमाई कलेक्टर आपके खाते के ईमेल और पासवर्ड से अलग लॉगिन है; वह कंटेनर कॉन्फ़िगर नहीं करता।

### बार-बार restart होने वाले कंटेनर को ठीक करें { #recover-a-container-that-keeps-restarting }

`RP_API_KEY` में पासवर्ड या कोई दूसरा गलत मान लेकर शुरू हुआ Repocket कंटेनर 403 `Access denined.` error लॉग करता है (यह spelling Repocket की है), बंद हो जाता है, और Docker उसे restart करता है। CashPilotClub की इमेज बदलने या कंटेनर restart करने से उसका environment नहीं बदलता, इसलिए एकमात्र रास्ता नया कंटेनर है:

1. डैशबोर्ड पर Repocket खोलें और **Remove** (हटाएँ) पर क्लिक करें। कुछ नहीं खोता: Repocket आपका बैलेंस और डिवाइस अपने पास रखता है।
2. Repocket फिर से डिप्लॉय करें और [Bandwidth sharing पेज](https://app.repocket.com/dashboard/share-internet) से API key डालें। CashPilotClub अब रिकॉर्ड किया पुराना मान मना कर देता है, इसलिए redeploy उसे वापस नहीं ला सकता।
3. एक मिनट बाद कनेक्ट होने की पुष्टि के लिए कंटेनर के लॉग और restart count देखें।

## Docker कॉन्फ़िगरेशन { #docker-configuration }

- **इमेज:** `repocket/repocket`
- **प्लेटफ़ॉर्म:** linux/amd64, linux/arm64

### एनवायरनमेंट वेरिएबल { #environment-variables }

| वेरिएबल | लेबल | ज़रूरी | गोपनीय | विवरण |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | हाँ | नहीं | आपके Repocket खाते का ईमेल |
| `RP_API_KEY` | API Key (UUIDv4, आपका पासवर्ड नहीं) | हाँ | हाँ | डैशबोर्ड के Bandwidth sharing पेज से आपकी Repocket API key (आपके खाते का पासवर्ड नहीं) |
