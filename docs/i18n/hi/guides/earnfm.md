---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **श्रेणी:** बैंडविड्थ साझा करना | **स्थिति:** सक्रिय
>
> **वेबसाइट:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

## विवरण { #description }

Earn.fm आपको इंटरनेट बैंडविड्थ साझा करने के लिए भुगतान करता है। डैशबोर्ड की UUID API key से प्रमाणीकरण होता है। हल्की Docker इमेज और सीधा-सादा डिप्लॉयमेंट।

## कमाई के अनुमान { #earning-estimates }

| मीट्रिक | मान |
|--------|-------|
| मासिक सीमा | $0 - $3 (अनुमान) |
| प्रति | डिवाइस |
| न्यूनतम भुगतान | $15 |
| भुगतान की आवृत्ति | अनुरोध पर |
| भुगतान के तरीके | क्रिप्टो, PayPal, गिफ़्ट कार्ड, बैंक |

> अपेक्षाकृत नया प्लेटफ़ॉर्म। कमाई स्थान और उपलब्ध बैंडविड्थ के हिसाब से बदलती है।

## निकासी { #cashing-out }

न्यूनतम $15। तरीके: BEP20 या Polygon पर USDT ($1 शुल्क) या TRC20 ($3 शुल्क), PayPal, $15 से Amazon या Starbucks गिफ़्ट कार्ड, या $1,000 से बैंक वायर जिसमें ट्रांसफ़र शुल्क काटे जाते हैं। पहले भुगतान से पहले बिलिंग प्रोफ़ाइल (कानूनी नाम और पता) भरनी होती है, जिसका उपयोग भुगतान रसीदों के लिए होता है।

## ज़रूरतें { #requirements }

| ज़रूरत | मान |
|-------------|-------|
| आवासीय IP | पसंदीदा; VPS/डेटा सेंटर की अनुमति है |
| हर IP पर डिवाइस | 1 |
| न्यूनतम बैंडविड्थ | कोई नहीं |
| GPU ज़रूरी | नहीं |
| न्यूनतम स्टोरेज | कोई नहीं |
| समर्थित प्लेटफ़ॉर्म | Docker, Linux |

## सेटअप निर्देश { #setup-instructions }

### 1. खाता बनाएँ { #1-create-an-account }

[Earn.fm](https://earn.fm/ref/GEISYB91) पर साइन अप करें।

<small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

### 2. अपनी API key पाएँ { #2-get-your-api-key }

साइन अप करने के बाद [app.earn.fm](https://app.earn.fm) > Account Settings पर जाएँ और अपनी UUID API key कॉपी करें।

### 3. CashPilotClub से डिप्लॉय करें { #3-deploy-with-cashpilot }

CashPilotClub वेब UI में **Catalog** (कैटलॉग) खोलें और **Earn.fm** पंक्ति में **Add** (जोड़ें) पर क्लिक करें, या ऊपर की पट्टी में **+ Add service** (+ सेवा जोड़ें) पर क्लिक करके उसे वहाँ चुनें। अपनी API key पेस्ट करें और **Deploy Earn.fm** (Earn.fm डिप्लॉय करें) पर क्लिक करें।

API key केवल क्लाइंट चलाती है। CashPilotClub डैशबोर्ड पर अपना बैलेंस देखने के लिए **Settings → Earnings collection** (सेटिंग्स → कमाई संग्रह) में अपना Earn.fm ईमेल और पासवर्ड जोड़ें।

## फ़्लीट संचालक (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm बड़े फ़्लीट के लिए **Fleetshare** नामक supplier tier भी देता है। Fleetshare को CashPilotClub कैटलॉग सेवा के रूप में सूचीबद्ध नहीं किया गया है: इसके लिए टीम से हाथ से अनुमोदन, online KYC और हस्ताक्षर किया supplier agreement चाहिए, और उसकी कंटेनर इमेज host networking इस्तेमाल करती है तथा Watchtower खींचती है, जो CashPilotClub के नेटवर्क-पृथक्करण और pinned-image डिफ़ॉल्ट से टकराता है। अगर आप योग्य फ़्लीट सीधे संचालित करते हैं, तो [Fleetshare की पूर्वापेक्षाएँ](https://docs.fleetshare.ch/get-started/prerequisits/) देखें।

## Docker कॉन्फ़िगरेशन { #docker-configuration }

- **इमेज:** `earnfm/earnfm-client`
- **प्लेटफ़ॉर्म:** linux/amd64, linux/arm64, linux/arm/v7

### एनवायरनमेंट वेरिएबल { #environment-variables }

| वेरिएबल | लेबल | ज़रूरी | गोपनीय | विवरण |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | हाँ | हाँ | app.earn.fm > Account Settings से UUID API key |
