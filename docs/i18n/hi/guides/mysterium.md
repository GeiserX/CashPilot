---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **श्रेणी:** बैंडविड्थ साझा करना | **स्थिति:** सक्रिय
>
> **वेबसाइट:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

## विवरण { #description }

MystNodes (Mysterium Network) blockchain तकनीक पर बना विकेंद्रीकृत VPN और proxy network है। ऐसा node चलाकर आप MYST tokens कमाते हैं जो उपयोगकर्ताओं को VPN, proxy और data scraping सेवाएँ देता है। इसे NET_ADMIN, SETUID और SETGID capabilities तथा TUN डिवाइस चाहिए, जिसे वह fenced earner bridge पर अपने network namespace के अंदर इस्तेमाल करता है। node प्रबंधन के लिए इसमें built-in web UI शामिल है। यह आवासीय और VPS दोनों कनेक्शनों पर काम करता है, पर referral bonus केवल आवासीय IP वाले nodes के लिए दिया जाता है।

## कमाई के अनुमान { #earning-estimates }

| मीट्रिक | मान |
|--------|-------|
| मासिक सीमा | $0 - $10 (अनुमान) |
| प्रति | डिवाइस |
| न्यूनतम भुगतान | 5 MYST |
| भुगतान की आवृत्ति | हर बार node के पास 5 MYST unsettled होने पर on-chain settlement अपने आप |
| भुगतान के तरीके | क्रिप्टो |

> कमाई MYST tokens में होती है। आवासीय IP पर काफ़ी ज़्यादा कमाई होती है। प्रबंधन के लिए node WebUI पोर्ट 4449 पर है, केवल उस मशीन पर प्रकाशित जिस पर वह चलता है (127.0.0.1); दूसरी मशीन से पहले SSH tunnel खोलें (`ssh -L 4449:127.0.0.1:4449 <host>`, फिर `http://127.0.0.1:4449` खोलें), या आगे reverse proxy लगाएँ (नीचे **WebUI address** देखें)। VPS स्वीकार है। ज़रूरी: पहली बार चलने के बाद node WebUI या CLI से अपना beneficiary (settlement) wallet सेट करें ताकि वह आपके mystnodes.com खाते से मेल खाए -- इससे on-chain कमाई आपके cloud डैशबोर्ड से जुड़ती है।

> **हर सार्वजनिक IP पर एक node।** Mysterium हर सार्वजनिक IP पते पर एक active node सख्ती से लागू करता है। उसी IP पर अतिरिक्त nodes offline दिखते हैं और कुछ नहीं कमाते। अगर उसी नेटवर्क पर Docker node पहले से चल रहा है तो फ़ोन पर न चलाएँ। अतिरिक्त nodes के लिए अलग सार्वजनिक IP इस्तेमाल करें (जैसे dual WAN, अलग स्थान)। किसी ऐसे पते के पीछे दूसरा node डिप्लॉय होने से पहले Fleet चेतावनी देता है जिस पर पहले से एक node है।

> **पोर्ट फ़ॉरवर्डिंग की सिफ़ारिश की जाती है।** कमाई अधिकतम करने के लिए node की UDP सीमा फ़ॉरवर्ड करें; नीचे **Port forwarding** देखें। इसके बिना कई VPN और proxy sessions कनेक्ट नहीं हो पाते, जिससे आय घटती है। node CashPilotClub के fenced bridge पर, या आपके अपने नेटवर्क (`CASHPILOT_CONTAINER_NETWORK`) पर चलता है, जहाँ firewall नियम आपको देने होते हैं ([Isolation](../isolation.md) देखें), साथ में `NET_ADMIN`, `SETUID` और `SETGID` capabilities होती हैं।

## निकासी { #cashing-out }

दबाने के लिए कोई बटन नहीं है। हर node के पास 5 MYST unsettled होते ही वह Polygon पर खुद settlement करता है, और लगभग 21% शुल्क में चला जाता है (20% Hermes शुल्क और छोटा transaction शुल्क), इसलिए हर settlement पर beneficiary wallet में लगभग 3.9 MYST पहुँचते हैं। हर node का TequilAPI उसके settlements को /transactor/settle/history पर सूचीबद्ध करता है। MystNodes पर "total earnings" आँकड़ा केवल पिछले 30 दिनों को कवर करता है; यह न बैलेंस है और न lifetime कुल। MystNodes rewards program के bonus MYST खुद settle नहीं होते: MystNodes help centre के अनुसार वितरण के 30 दिनों के भीतर Rewards पेज पर उनका दावा करें।

## ज़रूरतें { #requirements }

| ज़रूरत | मान |
|-------------|-------|
| आवासीय IP | नहीं |
| न्यूनतम बैंडविड्थ | कोई नहीं |
| GPU ज़रूरी | नहीं |
| न्यूनतम स्टोरेज | कोई नहीं |
| समर्थित प्लेटफ़ॉर्म | Docker, Windows, Macos, Linux, Android, Browser-Extension |

## सेटअप निर्देश { #setup-instructions }

### 1. खाता बनाएँ { #1-create-an-account }

[MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE) पर साइन अप करें।

<small>रेफ़रल लिंक: CashPilotClub के मेंटेनर को इससे कमीशन मिल सकता है।</small>

### 2. अपने क्रेडेंशियल पाएँ { #2-get-your-credentials }

node को खुद कोई क्रेडेंशियल नहीं चाहिए, और उसकी दोनों सेटिंग्स के डिफ़ॉल्ट हैं। CashPilotClub **Settings → Earnings collection** (सेटिंग्स → कमाई संग्रह) में आपके खाते के ईमेल और पासवर्ड से MystNodes में लॉग इन करता है; बैलेंस और lifetime आँकड़े node से आते हैं, जिसे वर्कर पढ़ता है।

### 3. CashPilotClub से डिप्लॉय करें { #3-deploy-with-cashpilot }

CashPilotClub वेब UI में **Catalog** (कैटलॉग) खोलें और **MystNodes** पंक्ति में **Add** (जोड़ें) पर क्लिक करें, या ऊपर की पट्टी में **+ Add service** (+ सेवा जोड़ें) पर क्लिक करके उसे वहाँ चुनें। दोनों फ़ील्ड के काम करने वाले डिफ़ॉल्ट हैं, इसलिए आप **Deploy MystNodes** (MystNodes डिप्लॉय करें) पर वैसे ही क्लिक कर सकते हैं।

## Docker कॉन्फ़िगरेशन { #docker-configuration }

- **इमेज:** `mysteriumnetwork/myst`
- **प्लेटफ़ॉर्म:** linux/amd64, linux/arm64, linux/arm/v7

### एनवायरनमेंट वेरिएबल { #environment-variables }

| वेरिएबल | डिफ़ॉल्ट | यह क्या करता है |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | वे host पते जिन पर node का WebUI (पोर्ट 4449) प्रकाशित होता है। comma से अलग, बिना स्पेस। |
| `UDP_PORTS` | `23000:23029` | वे UDP पोर्ट जिन्हें node sessions के लिए इस्तेमाल करता है, `start:end` के रूप में। वही सीमा फ़ॉरवर्ड करें। इसे 32768 से नीचे रखें (*पोर्ट फ़ॉरवर्डिंग* देखें)। बदलने के बाद डिफ़ॉल्ट पर वापस जाने के लिए उस मशीन से सेवा हटाएँ (उसका data volume रहता है) और फिर से डिप्लॉय करें। |

### पोर्ट फ़ॉरवर्डिंग { #port-forwarding }

हर session पहले node तक उसकी UDP सीमा पर सीधे पहुँचने की कोशिश करता है, और ऐसा न हो पाने पर
hole punching पर आता है, जिसमें कई buyers विफल हो जाते हैं। node केवल
`UDP_PORTS` की सीमा इस्तेमाल करता है (डिफ़ॉल्ट `23000:23029`), इसलिए ठीक वही
सीमा फ़ॉरवर्ड करें। अपने router पर एक नियम बनाएँ:

| फ़ील्ड | मान |
|---|---|
| Protocol | UDP |
| External ports | 23000-23029 (आपके `UDP_PORTS`) |
| Internal ports | वही, 23000-23029 |
| Internal IP | node चलाने वाली मशीन का LAN पता |

सीमा चुनने से पहले
[UDP पोर्ट सीमा चुनना](../mysterium-fence.md#choosing-the-udp-port-range) पढ़ें:
उसमें एक पोर्ट भी किसी दूसरे प्रोग्राम के पास होने पर node शुरू नहीं होता, और
Linux की ephemeral port range के अंदर की सीमा पर कभी भी कब्ज़ा हो सकता है। 2.0.6 तक डिप्लॉय किया
node ले जा रहे हैं? [अपने Mysterium node को सुरक्षा घेरे के पीछे ले जाना](../mysterium-fence.md)
का पालन करें।

उस मशीन को तय LAN पता दें (DHCP reservation), वरना lease बदलने के बाद नियम
गलत host की ओर इशारा करेगा। UPnP काम नहीं करता: node LAN सुरक्षा घेरे के पीछे है,
जो router को रोकता है, इसलिए वह router से फ़ॉरवर्ड माँग नहीं सकता। सीमा हाथ से फ़ॉरवर्ड करें। DMZ आख़िरी उपाय है। router का DMZ
बाकी सारा inbound ट्रैफ़िक node host को भेजता है, जिससे उस मशीन की दूसरी सेवाएँ
इंटरनेट के सामने खुल सकती हैं। DMZ केवल किसी समर्पित host पर इस्तेमाल करें जिस पर दूसरी
listening services न हों या जिसका host firewall node की UDP सीमा के बाहर का inbound ट्रैफ़िक रोकता हो।

node CashPilotClub के fenced bridge पर चलता है, और वर्कर मशीन पर सीमा को
1:1 प्रकाशित करता है (`23000/udp` से `23000/udp`, और आगे भी), इसलिए router का फ़ॉरवर्ड
वैसा ही है जैसा node के host नेटवर्क साझा करने पर था।

सीमा 32768 से नीचे रखें। पोर्ट 32768 से 60999 Linux की ephemeral range हैं: मशीन का कोई भी प्रोग्राम (DNS lookup, game client, browser) कुछ समय के लिए उनमें से एक पर कब्ज़ा कर सकता है। host नेटवर्क पर node पकड़े हुए पोर्ट को छोड़ देता था, पर Docker पूरी सीमा प्रकाशित करता है, इसलिए एक पकड़ा पोर्ट भी node की शुरुआत विफल कर देता है। फिर वर्कर पिछला node वापस लगाता है और बताता है कि कौन-सा पोर्ट पकड़ा था।

हर session में लगभग दो पोर्ट लगते हैं, इसलिए डिफ़ॉल्ट 30 पोर्ट एक साथ लगभग 15
sessions ले जाते हैं, जो home node को मिलने वाले sessions से ज़्यादा है। 20 से 30 पोर्ट की सीमा
काफ़ी है। ज़्यादा चौड़ी सीमा की लागत बढ़ती है और कुछ ठीक नहीं होता। Docker के डिफ़ॉल्ट
userland proxy के साथ हर प्रकाशित पोर्ट पर लगभग 2.5 MB memory लगती है (Docker
हर पोर्ट पर दो छोटे proxy processes शुरू करता है; 101 पोर्ट पर लगभग 250 MB मापा गया);
`"userland-proxy": false` के साथ ऐसे कोई processes नहीं होते। दोनों स्थितियों में
हर पोर्ट के साथ node को शुरू होने और हटने में ज़्यादा समय लगता है: 101 पोर्ट शुरू होने में 3.7 s और
हटने में 7.1 s लेते थे, 300 ने 11.7 s और 19.2 s लिए, 1,000 ने 51 s और
84 s लिए। CashPilotClub अधिकतम 300 पोर्ट की सीमा स्वीकार करता है। पहले से ज़्यादा चौड़ी सीमा पर चलता node
चलता रहता है, और सीमा संकरी न होने तक उसका redeploy मना कर दिया जाता है। जिस node के सभी sessions विफल हों, उसे पोर्ट की कमी नहीं है;
[UDP source ports बदलने वाले routers](#routers-that-rewrite-udp-source-ports) देखें।
2.0.6 तक डिफ़ॉल्ट `56000:56100` था और 2.0.7 तथा 2.1.0 में `56000:56029`, दोनों ephemeral range के अंदर। redeploy पर node अपनी रिकॉर्ड की सीमा रखता है,
जब तक वह सीमा 300 पोर्ट से चौड़ी न हो। उसे बदलने के लिए `UDP_PORTS` को
डिफ़ॉल्ट से अलग, 32768 से नीचे की खाली सीमा पर सेट करें, जैसे `23100:23129`, इससे मेल खाने के लिए router का फ़ॉरवर्ड बदलें, और redeploy करें। डिफ़ॉल्ट के बराबर मान
फ़ील्ड को वैसा ही छोड़ा हुआ समझा जाता है, इसलिए रिकॉर्ड की सीमा बनी रहेगी। डिफ़ॉल्ट ही लेने के लिए,
उस मशीन से सेवा हटाएँ (उसका data volume रहता है) और फिर से डिप्लॉय करें।

या रिकॉर्ड की सीमा रखें और उसे host पर reserve करें, ताकि kernel उसके
पोर्ट दूसरे प्रोग्रामों को देना बंद कर दे, फिर router छुए बिना redeploy करें।
`56000:56100` के लिए, node चलाने वाली मशीन पर पहले
`sysctl net.ipv4.ip_local_reserved_ports` पढ़ें: अगर उसमें पहले से ranges हैं, तो उनमें
`56000-56100` comma से अलग करके जोड़ें, और नीचे दोनों कमांड में वह पूरी सूची इस्तेमाल करें,
वरना पहली कमांड मौजूदा reservations हटा देगी।

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

`/etc/sysctl.d/` के नीचे की फ़ाइल इसे reboot के बाद भी बनाए रखती है। reservation केवल
kernel को अपनी ओर से वे पोर्ट देने से रोकता है: मशीन का कोई प्रोग्राम नंबर से
उनमें से एक bind करके फिर भी उसे ले सकता है, और node की शुरुआत पहले की तरह विफल होती है।
वर्कर host की सेटिंग नहीं पढ़ सकता (वह अपने नेटवर्क पर चलता है, जिसकी अपनी copy है),
इसलिए reserve करने के बाद भी सीमा के बारे में Fleet चेतावनी बनी रहती है; सीमा reserve हो जाने पर फिर भी redeploy करें।

**कोई दूसरी sysctl फ़ाइल boot पर reservation रद्द कर सकती है।** फ़ाइलें क्रम से पढ़ी जाती हैं
और `net.ipv4.ip_local_reserved_ports` सेट करने वाली आख़िरी फ़ाइल जीतती है। अगर
बाद में आने वाली कोई फ़ाइल, जैसे `99-something.conf`, किसी दूसरे प्रोग्राम के लिए भी इसे सेट करती है,
तो अगले reboot के बाद आपका reservation बिना किसी सूचना के चला जाता है। इसे सेट करने वाली हर फ़ाइल खोजें:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

पहले output में `reserved_ports` लाइन उसके ठीक ऊपर के header की है।

पूरी combined सूची एक फ़ाइल में रखें, इसे सेट करने वाली हर दूसरी
फ़ाइल में लाइन comment कर दें, और अगले reboot के बाद `sysctl net.ipv4.ip_local_reserved_ports`
फिर पढ़ें। अगर दूसरी फ़ाइल किसी package या उसे rewrite करने वाले tool की है, तो आपका edit नहीं टिकेगा:
इसके बजाय अपनी फ़ाइल को ऐसा नाम दें जो उसके बाद आए, ताकि combined सूची आख़िर में पढ़ी जाए।
`systemd-sysctl` (ऊपर की पहली कमांड) के साथ उसके output की आख़िरी फ़ाइल जीतती है; वह
`/etc/sysctl.conf` को केवल `99-sysctl.conf` link से पढ़ता है, इसलिए उसके बाद नाम वाली फ़ाइल,
जैसे `zz-mysterium.conf`, फिर भी उसे override करती है। `sysctl --system` और बिना systemd के,
हर directory के बाद `/etc/sysctl.conf` पढ़ा जाता है और कोई फ़ाइल नाम उसके बाद नहीं आता:
अगर दूसरा setter वहाँ है, तो उसी लाइन में combined सूची रखें। अगर कोई tool खुद `/etc/sysctl.conf`
rewrite करता है, तो उसी tool की सेटिंग्स में combined सूची सेट करें, वरना अगली rewrite आपका reservation हटा देगी।

**`DOCKER-USER` में आपका अपना firewall sessions को रोक सकता है।** node के
CashPilotClub के bridge पर आने के बाद उसकी UDP सीमा के customer packets कंटेनर को फ़ॉरवर्ड होते हैं,
अब host को खुद नहीं दिए जाते। वे Docker की `DOCKER-USER` chain से गुज़रते हैं।
अगर आपका अंत ऐसे नियम पर होता है जो इंटरनेट से आने वाली चीज़ रोकता है,
जैसे `-i <wan interface> -j DROP`, तो फ़ॉरवर्ड की सीमा का हर session वहीं रुक जाता है।
उस drop के ठीक ऊपर अपने interface और सीमा के साथ नियम जोड़ें,
और अपने मौजूदा deny नियमों के नीचे, ताकि वे लागू रहें। यह packet को स्वीकार करने के बजाय
Docker के अपने नियमों पर लौटाता है, इसलिए unpublished पोर्ट के लिए Docker का filter अब भी
लागू रहता है। drop की position `sudo iptables -L DOCKER-USER --line-numbers` से खोजें
और उसी नंबर पर insert करें। `cp-isolated` वह bridge है जो CashPilotClub बनाता है;
अपने नेटवर्क (`CASHPILOT_CONTAINER_NETWORK`) पर उस नेटवर्क का bridge इस्तेमाल करें:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

packet के इस chain तक पहुँचने पर Docker destination बदल चुका होता है,
इसलिए अकेला `--dport` किसी दूसरे कंटेनर से भी मेल खा सकता है जो किसी
दूसरे host पोर्ट को इस सीमा के पोर्ट पर map करता हो। `--ctorigdstport` match उस पोर्ट की भी
जाँच करता है जिस पर packet भेजा गया था, और `--ctstate DNAT` यह कि Docker ने उसे बदला,
जो केवल published पोर्ट को मिलता है। node अपनी सीमा 1:1 प्रकाशित करता है और
उन host पोर्ट को रखता है, इसलिए केवल उसके अपने sessions मेल खाते हैं।

फिर इसे वहाँ सहेजें जहाँ से boot पर नियम load होते हैं (उदाहरण के लिए
`/etc/iptables/rules.v4`, `netfilter-persistent` के साथ), उसी क्रम में, वरना
reboot के बाद यह चला जाएगा। सहेजी फ़ाइल की तुलना live chain से करें
(`sudo iptables -S DOCKER-USER`), क्योंकि वे अलग हो सकते हैं, और अगले reboot के बाद
live chain फिर जाँचें।

node की अपनी जाँच इसकी पुष्टि करती है। बदलाव के ठीक बाद समय लिखें,
नए session की प्रतीक्षा करें, फिर केवल उस समय के बाद का लॉग पढ़ें, ताकि पुरानी
सफलता इसका जवाब न बन जाए:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

इसमें `All ports [...] are reachable` दिखना चाहिए। वह लाइन brackets में दिए पोर्ट को
कवर करती है, इसलिए उनकी तुलना अपनी सीमा से करें।

**इसे जाँचें।** कुछ sessions के बाद, node चलाने वाली मशीन पर:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` का अर्थ है कि buyers के packets फ़ॉरवर्ड से
node तक पहुँचते हैं। इससे sessions के काम करने का प्रमाण नहीं मिलता: इसके लिए node के
जवाब उन पोर्ट से निकलना भी ज़रूरी है जिनका उसने विज्ञापन किया, और UDP source ports बदलने वाला router
इस लाइन के `true` रहते हुए भी इसे तोड़ देता है ([UDP source ports बदलने वाले routers](#routers-that-rewrite-udp-source-ports) देखें)।
केवल `Method:manual Success:false` लाइनें, जिनके बाद हर बार
`Method:holepunching` आए, बताती हैं कि फ़ॉरवर्ड काम नहीं करता। node का `/nat/type` फ़ॉरवर्डिंग काम करे या न करे,
`prcone` बताता रहता है, इसलिए उस पर न जाएँ।

CashPilotClub भी हर 30 मिनट में यह जाँचता है। जब किसी node के पिछले 6 घंटे में कम से कम पाँच
direct connections विफल हुए हों और एक भी सफल न हुआ हो, तो डैशबोर्ड उसे **Needs fixing** (ठीक करना है) के नीचे
फ़ॉरवर्ड की सीमा और पते के साथ सूचीबद्ध करता है। session के सीधे कनेक्ट होते ही आइटम खुद हट जाता है।
जिस node के अभी sessions नहीं हुए उसे चिह्नित नहीं किया जाता। डैशबोर्ड अपनी सूची हर घंटे, या
खोलने पर फिर से load करता है।

उसी 30 मिनट के चक्र में वर्कर node से भी read-only रूप में Mysterium की
monitoring स्थिति और आख़िर में पूरे हुए पाँच sessions पूछता है। monitoring स्थिति `failed` होने पर,
और उन पाँचों sessions के बिना data लिए लगभग एक मिनट बाद खत्म होने पर, वह node को **Needs fixing** (ठीक करना है) के नीचे
सूचीबद्ध करता है। `/dev/net/tun` या `SETUID`/`SETGID` की कमी को नकार देने के बाद,
दोनों अगले सेक्शन की समस्या की ओर इशारा करते हैं।

### UDP source ports बदलने वाले routers { #routers-that-rewrite-udp-source-ports }

**लक्षण।** node online है, उसकी पोर्ट जाँच `All ports [...] are reachable` कहती है
और लॉग `Method:manual Success:true` दिखाता है, फिर भी वह कुछ नहीं कमाता।
हर session लगभग 60 सेकंड बाद दोनों दिशाओं में 0 bytes के साथ खत्म होता है:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` का जवाब `{"status":"failed"}` होता है,
`/node/monitoring-agent-statuses` में `connect_fail` दिखता है और `tun_device_problem` नहीं,
node की STUN जाँच `NATType:restricted` लॉग करती है जबकि काम करने वाली लाइन
`full` देती है (`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
और Mysterium की discovery अधिकांश buyers को node देना बंद कर देती है। `SETUID`/`SETGID`
या `/dev/net/tun` की कमी भी काफ़ी ऐसी दिखती है; पहले [नीचे के सेक्शन](#running-but-not-earning-monitoring-failed-quality-0) से उन्हें नकार दें।

**कारण।** मशीन के आगे का router address-dependent mapping इस्तेमाल करता है जो inbound ट्रैफ़िक के बाद चालू होती है।
जब तक external port P पर कुछ अंदर नहीं आया, P से निकलने वाले flows अपना नंबर रखते हैं।
P पर बाहर से कोई packet आते ही, P से किसी दूसरे पते पर जाने वाला हर बाद का outgoing flow बदले source port के साथ निकलता है।
packet किसी चीज़ तक पहुँचे या न पहुँचे, ऐसा होता है: host के firewall द्वारा रोके गए पोर्ट भी प्रभावित होते हैं।

हर Mysterium session ठीक यही करता है। session से पहले node की पोर्ट जाँच echo server से
session port पर एक packet अंदर भिजवाती है, ताकि वह पोर्ट अब चिह्नित हो जाए। फिर node उस पोर्ट से buyer को जवाब देता है,
router जवाब का source port बदल देता है, और buyer का client उसे छोड़ देता है, क्योंकि वह
ऐसे पोर्ट से आया जिसका node ने कभी विज्ञापन नहीं किया। session बनता है, एक byte नहीं ले जाता,
और timeout हो जाता है। पूरे समय inbound काम करता है, इसलिए केवल inbound जाँचने वाली हर जाँच pass होती है।
चौड़ी `UDP_PORTS` सीमा मदद नहीं करती: हर session इस्तेमाल से पहले अपना पोर्ट चिह्नित करता है।

इनमें से कुछ boxes (अक्सर built-in router वाला ISP fibre box) outgoing UDP पोर्ट को जोड़ियों में भी
reserve करते हैं: वे port P map करते समय P XOR 1 रखते हैं
(23000 और 23001, 23002 और 23003), और partner port से आने वाला बाद का flow
किसी random पोर्ट से निकलता है। यह असली है पर द्वितीयक। अकेले इसने केवल कुछ प्रतिशत पोर्ट बदले,
और चौड़ी सीमा में लगभग कोई नहीं।

**पुष्टि करें।** निर्णायक परीक्षण है दूसरे नेटवर्क से किसी पोर्ट पर एक packet अंदर भेजना,
फिर public STUN server से पूछना कि उसी पोर्ट से बाहर के flow के लिए उसे कौन-सा पोर्ट दिखता है।
इसके लिए आपके home network के बाहर दूसरी मशीन चाहिए (phone hotspot, VPS, किसी मित्र की लाइन)
और node बंद करके कुछ मिनट, क्योंकि node `UDP_PORTS` के हर पोर्ट को रखता है।
CashPilotClub STUN वाले हिस्से के लिए एक छोटी script देता है, जिसे Python 3 के अलावा कुछ नहीं चाहिए:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py)।
इसे Docker Engine वाले Linux host पर चलाएँ: Docker Desktop (macOS, Windows) हर कंटेनर के आगे
अपना NAT रखता है, जो router कुछ भी करे, हर पोर्ट बदल देता है।

1. node की मशीन पर पहले script और इमेज लाएँ, ताकि router की स्थिति ताज़ा होने पर
   कुछ डाउनलोड न करना पड़े:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. `UDP_PORTS` में दो odd पोर्ट चुनें, मान लीजिए `23011` और `23021`, और
   CashPilotClub डैशबोर्ड के **Stop** (रोकें) से node रोकें। सादा `docker stop` आपके जानबूझकर रोकने के रूप में
   रिकॉर्ड नहीं होता, इसलिए परीक्षण के बीच वर्कर node फिर शुरू कर सकता है।
   odd पोर्ट इसलिए, क्योंकि script हर जोड़ी का odd पोर्ट पहले जाँचती है: उसका even partner दूसरे नंबर पर आता है,
   और नीचे का pairing प्रभाव बिना बाहर से packet के उसे बदल सकता है।
3. बाहरी मशीन से अपने सार्वजनिक पते के `23021` पर एक packet भेजें
   (और `23011` पर कुछ नहीं):
   `echo x | nc -u -w1 <your public IP> 23021`।
   `nc` नहीं बता सकता कि packet पहुँचा या नहीं। पक्का जानने के लिए, भेजते समय
   node की मशीन पर उसे देखें:
   `sudo tcpdump -ni any -c 1 udp port 23021`। कुछ न दिखे तो packet गलत पते पर गया
   या फ़ॉरवर्ड उस पोर्ट को कवर नहीं करता, और दोनों पोर्ट का `kept` आना कुछ साबित नहीं करता।
4. एक मिनट के भीतर, node की मशीन पर दोनों जोड़ियों के लिए host नेटवर्क पर script चलाएँ:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. डैशबोर्ड के **Start** (शुरू करें) से node फिर शुरू करें।

केवल दो odd पोर्ट पढ़ें। इस mapping वाले router पर `23021` का परिणाम
`REWRITTEN` और `23011` का `kept` आता है। काम करने वाले router पर दोनों अपना नंबर रखते हैं।
अगर `23011` भी बदला हो, तो दो दूसरे odd पोर्ट के साथ चरण 2 से 5 फिर चलाएँ:
चरण 3 की `nc` और `tcpdump` कमांड में नया पोर्ट डालें, और चरण 4 के हर `--start` को
अपने दो पोर्ट में से किसी एक के ठीक नीचे की even संख्या दें। जब आपकी `UDP_PORTS` सीमा में ये पोर्ट न हों तब भी ऐसा ही करें।
अगर हर पोर्ट बदला आए, तो कुछ हर पोर्ट बदल रहा है; नीचे देखें।

बिना inbound packet चलाई गई script केवल द्वितीयक pairing प्रभाव खोजती है।
वह इसके लिए node चलते हुए, node के network namespace के अंदर भी काम करती है:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

पोर्ट की जोड़ियाँ भी बनाने वाले router पर हर जोड़ी का even पोर्ट बदला आता है:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

काम करने वाली लाइन पर हर पोर्ट अपने नंबर के साथ आता है। जब हर पोर्ट बदला आता है,
script इसे अलग बताती है: यह ऐसा NAT है जो हर पोर्ट बदलता है
(symmetric NAT, carrier-grade NAT, VPN, या Docker Desktop का अपना NAT)।
परीक्षण केवल बिना फ़ॉरवर्ड वाले पोर्ट मापता है, इसलिए यह नहीं बताता कि `UDP_PORTS` का आपका फ़ॉरवर्ड
node तक पहुँचता है या नहीं: यह node की अपनी पोर्ट जाँच बताती है। carrier-grade NAT के पीछे कोई फ़ॉरवर्ड उस तक नहीं पहुँचता;
VPN के पीछे केवल वह पहुँचता है जिसका provider आपको UDP पोर्ट फ़ॉरवर्ड करता हो।
script तब 0 के साथ बंद होती है जब हर जोड़ी परीक्षित हो और हर पोर्ट अपना नंबर रखे,
1 जब एक बदला हो, 2 जब किसी STUN server ने जवाब न दिया हो, और 3 जब कुछ न बदला हो
पर किसी जोड़ी की पूरी जाँच न हो सकी हो (ऐसा पोर्ट जो bind न हो सका या जिसका जवाब न मिला),
इसलिए परिणाम pairing के बारे में कुछ नहीं कहता; दूसरे `--start` के साथ फिर चलाएँ।
`--start` और `--pairs` से असली पोर्ट न बनने पर यह 4 के साथ बंद होती है, और मशीन के socket न खोल पाने पर 5 के साथ।
यह पहले Google के STUN server और Google के जवाब न देने पर Cloudflare के server को आज़माती है।
यह public STUN server को केवल कुछ packets भेजती है; node को नहीं छूती।
`--start` जाँचने वाला पहला पोर्ट चुनता है (डिफ़ॉल्ट 34100); इसे `UDP_PORTS` के बाहर रखें,
जिनके पोर्ट node रखता है।

**host के अपने NAT को नकारें।** कंटेनर के packets router तक पहुँचने से पहले host पर Docker के
NAT से भी गुज़रते हैं। वह NAT source port रखता है, जब तक उस पर दो flows न टकराएँ,
जो दुर्लभ है, पर तब वह दूसरा चुनता है और ठीक router के साथ भी script `REWRITTEN` बताती है।
router का बदलाव दोहराता है, टकराव नहीं, इसलिए script दो बार चलाएँ। (ऊपर का निर्णायक परीक्षण
host नेटवर्क पर चलता है और Docker के NAT से बिल्कुल नहीं गुज़रता।)
इसे सीधे देखने के लिए, किसी run के एक मिनट के भीतर host की connection table देखें
(host पर root के रूप में, `conntrack` tool इंस्टॉल होना चाहिए):

```bash
conntrack -L -p udp --orig-port-src 34100
```

लाइन का दूसरा हिस्सा host द्वारा अपेक्षित जवाब है। जब उसका `dport=` अब भी `34100` हो,
तो host ने packet अपने पोर्ट से बाहर भेजा और बदलाव उसके आगे, router पर हुआ।
अलग होने पर host के NAT ने उसे बदला, और परीक्षण router के बारे में कुछ नहीं कहता।

**समाधान।** इस तरह के router पर चौड़ी `UDP_PORTS` सीमा मदद नहीं करती (*कारण* देखें)।
जो काम करता है:

1. **अपने router के साथ bridge mode।** ISP box को bridge mode में डालें (कुछ ISP इसे ONT mode या "router off" कहते हैं)
   और अपने ऐसे router पर NAT करें जो source ports रखता हो और endpoint से स्वतंत्र mapping करता हो
   (जिसे अक्सर endpoint-independent mapping या "full cone" NAT कहा जाता है); अधिकांश Linux-based routers और OpenWrt ऐसा करते हैं।
   फिर अपने router पर `UDP_PORTS` फ़ॉरवर्ड करें। अगर ISP box में ही इन नामों की कोई सेटिंग है,
   तो उसे चालू करना काफ़ी हो सकता है। कीमत: पूरा घर कुछ मिनट offline रहता है, और ISP की मदद लग सकती है।

बिना सफलता के आज़माया गया: node की पोर्ट जाँच छोड़ना।
`traversal = "holepunching"` को node की `config-mainnet.toml` में रखने पर, node
manual method और उसकी पोर्ट जाँच छोड़ता है, और hole punching पर आ जाता है।
प्रभावित node पर यह 90 मिनट चला: हर config exchange ने `Method:holepunching Success:true`
लॉग किया, फिर भी किसी buyer ने कभी acknowledge नहीं किया और कोई session शुरू नहीं हुआ,
और monitoring failed रही। कोशिशें NATS पर node के config जवाब के बाद,
peers के बीच किसी packet से पहले रुक गईं, इसलिए कारण का एक हिस्सा buyer की ओर हो सकता है;
इसकी अभी पूरी व्याख्या नहीं हुई है। हम इसकी सिफ़ारिश नहीं करते।

बदलाव के बाद निर्णायक परीक्षण फिर चलाएँ। inbound packet पाए पोर्ट के अपना नंबर रखने के बाद,
Mysterium की monitoring कुछ घंटों में node को फिर score करती है, अगले sessions data ले जाते हैं,
और **Needs fixing** (ठीक करना है) आइटम खुद हट जाता है।

### WebUI address { #webui-address }

node CashPilotClub के fenced bridge पर अपने network namespace में चलता है। उसका
WebUI उस namespace के हर पते पर सुनता है, और वर्कर `UI_ADDRESS` के host पतों पर
पोर्ट 4449 प्रकाशित करता है। डिफ़ॉल्ट रूप से यह केवल `127.0.0.1` है: मशीन के बाहर की कोई चीज़
उस तक नहीं पहुँच सकती, और CashPilotClub को इसकी ज़रूरत नहीं है। वर्कर node के बैलेंस और lifetime को node के अपने Tequila API से, कंटेनर के अंदर से पढ़ता है।

आगे reverse proxy लगाने के लिए वह एक पता जोड़ें जिससे proxy कनेक्ट करता है और
`127.0.0.1` को पहले रखें, जैसे `127.0.0.1,172.18.0.1`:

- **उसी मशीन पर Docker में proxy:** proxy के Docker नेटवर्क का gateway
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`)।
  केवल उस नेटवर्क के कंटेनर उस तक पहुँच सकते हैं। node डिप्लॉय होने से पहले वह नेटवर्क बनाएँ:
  Docker ऐसे पते पर प्रकाशित करने से मना कर देता है जो host के पास नहीं है, और deploy विफल होता है।
- **दूसरी मशीन पर proxy:** इस मशीन का LAN पता। तब LAN की कोई भी चीज़
  WebUI तक पहुँच सकती है। published पोर्ट Docker के फ़ॉरवर्डिंग से गुज़रता है,
  इसलिए host का `INPUT` नियम उसे सीमित नहीं करता; `DOCKER-USER` chain के नियम से उसे सीमित करें,
  या proxy को उसी मशीन पर रखें।

कभी `0.0.0.0` नहीं: इससे WebUI मशीन के हर पते पर प्रकाशित होता है।
Tequila API (4050) कभी प्रकाशित नहीं होता; WebUI उस तक node के अंदर से पहुँचता है।

दूसरी मशीन से WebUI पेज का लगातार load होते रहना बताता है कि रास्ते की कोई चीज़
request को चुपचाप रोक रही है: NAT, बिना port forward वाला hypervisor, या
firewall। browser timeout तक प्रतीक्षा करता है। दो बातें जाँचें। पहली, क्या
आपके खोले पते पर 4449 प्रकाशित है (`docker ps` bindings दिखाता है)? अगर
नहीं, तो सादा LAN तुरंत "connection refused" दिखाता है, पर बीच का NAT या firewall
इसे अनंत प्रतीक्षा में बदल देता है। दूसरी, अगर 4449 वहाँ प्रकाशित है, तो भी रास्ते का firewall
उसे रोकता है: `DOCKER-USER` chain में उसकी अनुमति दें, या hypervisor पर उसे फ़ॉरवर्ड करें।
SSH tunnel (`ssh -L 4449:127.0.0.1:4449 <host>`, फिर `http://127.0.0.1:4449` खोलें)
दोनों से बचता है।

my.mystnodes.com का **Node settings** बटन node द्वारा बताए local IP से लिंक करता है।
CashPilotClub के bridge वाले node के लिए यह आम तौर पर कंटेनर का internal पता होता है,
इसलिए बटन WebUI नहीं खोल सकता। इसके बजाय SSH tunnel इस्तेमाल करें
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535))।

इसे deploy form में सेट करें और उस मशीन का node redeploy करें; हर वर्कर अपना
मान रखता है। केवल loopback पर वापस जाने के लिए `localhost` डालें: form पहले से भरे
`127.0.0.1` को अछूता मानता है और उस मशीन के लिए रिकॉर्ड किया पता रखता है।

### Activity पेज { #activity-page }

node के पास अपना network namespace है, इसलिए [Activity](../activity.md)
पेज उसे किसी दूसरे earner की तरह पढ़ता है। VPN customers के लिए node द्वारा फ़ॉरवर्ड किया ट्रैफ़िक
उस namespace के अंदर kernel द्वारा route होता है और वहाँ नहीं दिखता।

## समस्या निवारण { #troubleshooting }

### "चल रहा है पर कमाई नहीं कर रहा": monitoring failed, quality 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**लक्षण।** कंटेनर चालू है और उसके लॉग स्वस्थ दिखते हैं। MystNodes आपको ईमेल करता है
*"we're temporarily unable to track its status"*. डैशबोर्ड पर quality score नहीं दिखता,
और कमाई स्थिर रहती है।

**कारण।** node अपना VPN interface नहीं उठा सकता। ऐसा दो तरीकों से होता है,
और बाहर से दोनों एक जैसे दिखते हैं: node फिर भी शुरू होता है, register होता है,
और network पर खुद का विज्ञापन करता है, पर कोई ट्रैफ़िक नहीं ले जाता।

1. **कंटेनर में `/dev/net/tun` नहीं है।** Mysterium इसी से `wireguard`
   और `dvpn` देता है।
2. **कंटेनर में `SETUID` और `SETGID` capabilities नहीं हैं।** node root के रूप में चलता है
   और फिर भी `sudo ip ...` और `sudo iptables ...` से अपना interface और firewall कॉन्फ़िगर करता है।
   sudo रास्ते में uid और gid बदलता है, और `--cap-drop ALL` से शुरू किया कंटेनर
   उन दो capabilities को वापस जोड़े बिना ऐसा नहीं कर सकता। डिवाइस मौजूद और सही हो सकता है
   और फिर भी node उसे इस्तेमाल नहीं कर सकता।

**पुष्टि करें।** node से ही पूछें। उसका Tequila API (4050) host पर प्रकाशित नहीं है,
इसलिए कंटेनर के अंदर से पूछें:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

गायब डिवाइस (कारण 1) ऐसा दिखता है:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

डिवाइस मौजूद और capabilities गायब होने पर (कारण 2), node केवल
`connect_fail` बताता है:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

दोनों स्थितियों में `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status`
`{"status":"failed"}` लौटाता है।

फिर हर कारण जाँचें। दोनों कमांड कंटेनर की अपनी सीमाओं के अंदर चलती हैं, इसलिए
वे ठीक तब विफल होती हैं जब node विफल होता है:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

कारण 2 कंटेनर लॉग में भी, शुरुआत पर और हर कोशिश किए session पर एक बार दिखता है:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**समाधान।** अगर CashPilotClub ने कंटेनर डिप्लॉय किया था, तो CashPilotClub v1.36.6 या नए पर
**डैशबोर्ड से Mysterium redeploy करें**, वर्कर भी उसी संस्करण पर हो।
डैशबोर्ड node को **Redeploy** (फिर से डिप्लॉय करें) बटन के साथ **Needs fixing** (ठीक करना है) में सूचीबद्ध करता है।
कैटलॉग डिवाइस और capabilities घोषित करता है, redeploy दोनों लागू करता है,
और `mysterium-data` वॉल्यूम फिर इस्तेमाल होता है, इसलिए node अपनी पहचान रखता है।

पहले mount जाँचें:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`।
अगर उसमें `bind` लिखा है, तो कंटेनर CashPilotClub के बाहर बनाया या बदला गया था और
redeploy उसे `mysterium-data` वॉल्यूम पर ले जाएगा, जिसमें अलग पहचान है।
उस कंटेनर के लिए नीचे के हाथ से करने वाले चरण इस्तेमाल करें।

CashPilotClub के बाहर बनाए कंटेनर के लिए, उसे डिवाइस और तीनों
capabilities के साथ फिर से बनाएँ। कंटेनर अभी जिस data directory या volume का उपयोग करता है
वही **माउंट करें** (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`);
दूसरे से node की नई पहचान शुरू होती है।

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

अगर reverse proxy इस node के WebUI तक पहुँचता है, तो उसके कनेक्ट होने वाले हर पते के लिए
`-p <address>:4449:4449` जोड़ें। वर्कर का guard केवल CashPilotClub द्वारा डिप्लॉय किए nodes को कवर करता है,
इसलिए यह हाथ से बनाया कंटेनर बनाया जाता है, शुरू नहीं किया जाता, और उसकी कोई
restart policy नहीं है: वर्कर के सुरक्षा घेरा लगाने से पहले Docker उसे शुरू नहीं करना चाहिए।
इसे अभी और हर reboot के बाद केवल तब शुरू करें जब सुरक्षा घेरे का host नियम मौजूद हो
(nftables backend; `iptables-legacy` वाले पर इसके बजाय `sudo iptables-legacy -t mangle -S CP-IN | grep -q host` जाँचें):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

यह जाँचता है कि table मौजूद है, वर्कर की तरह उसके हर नियम की जाँच नहीं।
डैशबोर्ड का redeploy इस कंटेनर को अपने नियंत्रण में नहीं लेता: Docker socket proxy के पीछे
वर्कर ऐसा कंटेनर रोक या हटा नहीं सकता जिसे उसने शुरू नहीं किया था, इसलिए जब तक आप इसे खुद नहीं हटाते
redeploy विफल होता है। वर्कर द्वारा डिप्लॉय किया node अपनी पहचान `mysterium-data` वॉल्यूम पर रखता है,
इसलिए जब तक उस वॉल्यूम में इस node का data पहले से न हो, यह नया node है।

सत्यापित करें कि यह लागू हुआ:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**आपकी पहचान सुरक्षित है।** वह mounted data directory में रहती है
(`/var/lib/mysterium-node/keystore/`), कंटेनर में नहीं, इसलिए कंटेनर फिर से बनाने पर
वही node पहचान और उसकी जमा reputation बनी रहती है। `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
से पुष्टि करें (Tequila API केवल node के अंदर सुनता है); पता बिना बदलाव का होना चाहिए।

**host पर**, `/dev/net/tun` मौजूद होना चाहिए (`ls -l /dev/net/tun`)। न हो तो
`modprobe tun` से module load करें।

सुधार के बाद MystNodes की अपनी monitoring को node को फिर score करने में समय लगता है।
डैशबोर्ड के बजाय node के अपने `monitoring-agent-statuses` से निर्णय करने से पहले कई घंटे दें।

> **कैटलॉग में सुधार हो चुका है।** v1.5.1 से इसमें `/dev/net/tun` घोषित है और
> v1.36.6 से `SETUID` तथा `SETGID` capabilities, इसलिए CashPilotClub द्वारा डिप्लॉय किया कंटेनर
> यह सब पाता है। उससे पहले डिप्लॉय किया कंटेनर अपनी पुरानी बनावट रखता है
> जब तक आप उसे UI से redeploy नहीं करते।
