---
source_hash: db2bae11fa9c
---
# CashPilotClub की तुलना { #how-cashpilot-compares }

यह पेज CashPilotClub की तुलना उन दूसरे खुले प्रोजेक्ट से करता है जो Docker में कई निष्क्रिय आय ऐप चलाते हैं। हमने हर प्रोजेक्ट को 2026-12-09 को जाँचा: उसका सबसे नया commit और रिलीज़, उसके stars, और वे बंद हो चुके प्रदाता जिन्हें वह अब भी शुरू करता है। उसी दिन हमने IGM और CashFactory का हर सेल भी फिर से पढ़ा। money4band और HA add-ons के कॉलम नीचे बताए गए रिलीज़ के बारे में हैं, जिन्हें हमने 2026-11-04 को पढ़ा। CashPilotClub का कॉलम हमने 2026-11-28 को पढ़ा, और InternetIncome का 2026-12-09 को। किसी दूसरे प्रोजेक्ट के बारे में हर सेल उस फ़ाइल से लिंक होता है जिससे वह आया है, एक तय commit पर, ताकि आप खुद जाँच सकें। अगर कोई सेल ग़लत या पुराना है, तो कृपया [एक issue खोलें](https://github.com/GeiserX/CashPilot/issues)।

## तुलना किए गए प्रोजेक्ट { #projects-compared }

| प्रोजेक्ट | हमने क्या जाँचा | 2026-12-09 को Stars | लाइसेंस |
|---|---|---|---|
| [money4band][m4b-tree] | रिलीज़ 5.0.0, tag commit `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | रिलीज़ 3.0.0-beta.10, tag commit `79f0193` (2026-12-04), साथ में इसके closed binary के बारे में README के दावे | 245 | Proprietary, [अपना लाइसेंस v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` पर `91c3389` (2026-12-07) | 259 | कोई LICENSE फ़ाइल नहीं। [README][ii-license] मूल को कॉपी करने की अनुमति देता है और बदली हुई कॉपियाँ बाँटने से मना करता है |
| [CashFactory][cf-tree] | `main` पर `0ff4bd0` (2025-04-08) | 410 | [LICENSE][cf-license-file] फ़ाइल GPL-3.0 है, पर [README][cf-license] बदली हुई कॉपियाँ बाँटने से मना करता है |
| [home-assistant-passive-income][ha-tree] (HA add-ons) | रिलीज़ 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | `main` पर मौजूदा कैटलॉग: इसके कॉलम की संख्याएँ स्वचालित रूप से बनाई जाती हैं, इसलिए वे कैटलॉग के हर बदलाव के साथ बदलती हैं | 91 | GPL-3.0 |

जब हमने जाँचा, तब money4band की दो कोड लाइनें थीं। इसकी डिफ़ॉल्ट branch `main` (`3bfafb1`) में 4.x कोड था, और रिलीज़ 5.0.0 एक अलग इतिहास से बना था। तब से `main` 5.x पर आ गई है। यह `de001e9` (2026-11-23) पर है, रिलीज़ 5.1.2 के तीन commits बाद। यह पेज रिलीज़ 5.0.0 की तुलना करता है।

IGM का वेब UI, फ़्लीट प्रबंधन और installer binary closed source हैं और इसकी रिपॉज़िटरी में नहीं हैं। जहाँ कोई सेल उन पर निर्भर है, वहाँ लिखा है "README claims" और README की लाइन का लिंक है। IGM के कॉलम में बाकी सब कुछ रिपॉज़िटरी की shell scripts और compose फ़ाइलों से आता है।

छोड़े गए: [earning-machine](https://github.com/jf-m/earning-machine) और [passiveMachine](https://github.com/Xpl0itU/passiveMachine) में 2024 के बाद कोई commit नहीं हुआ है। GitHub खोज में ऐसा कुछ और नहीं मिला जिसकी देखभाल होती हो और जो एक से ज़्यादा ऐप चलाता हो, केवल एक-ऐप वाली इमेज मिलीं।

## संक्षेप में { #short-version }

- **InternetIncome, money4band, IGM और, v1.69.0 से, CashPilotClub प्रॉक्सी के ज़रिए कई IP पर कमा सकते हैं।** पहले तीन हर ऐप को हर प्रॉक्सी के लिए एक बार चलाते हैं, और प्रॉक्सी InternetIncome की मुख्य सुविधा है। CashPilotClub किसी वर्कर पर पहले से डिप्लॉय की गई सेवा की अतिरिक्त कॉपियाँ चलाता है, हर एक SOCKS5, HTTP CONNECT या Tailscale exit-node प्रॉक्सी के ज़रिए ([प्रॉक्सी कॉपी](proxies.md))।
- **InternetIncome 25 ऐप शुरू करता है, IGM 20 और CashPilotClub का वर्कर <!-- n:docker -->31<!-- /n -->।** CashPilotClub कुल मिलाकर ज़्यादा सेवाओं (<!-- n:live -->63<!-- /n -->) पर नज़र रखता है, क्योंकि यह उन browser extension, डेस्कटॉप और GPU सेवाओं को भी देखता है जिन्हें यह नहीं चलाता। v1.64.0 से यह आपकी बताई कोई भी इमेज [कस्टम सेवा](custom-services.md) के रूप में भी चला सकता है।
- **money4band और IGM आपके लिए दैनिक इनाम क्लेम करते हैं, और CashPilotClub नहीं करता।** money4band और IGM ऐप इमेज को Watchtower से अपडेट रखते हैं। money4band में Docker socket Watchtower के पास रहता है। IGM में, IGM Guard के उसे बदल देने के बाद वह socket proxy के ज़रिए काम करता है, और Guard बंद होने पर socket उसी के पास रहता है। v3.2.1 से CashPilotClub की अपनी दैनिक जाँच है, जो उसके socket proxy के ज़रिए होती है। नए इंस्टॉल अपने आप अपडेट होते हैं, और अपग्रेड किए गए इंस्टॉल में यह जाँच शुरू में बंद रहती है। यह digest से पिन की गई इमेज को छोड़ देती है। जब कोई नया build विफल होता है, तो यह पुराने कंटेनर को फिर से शुरू करती है, और अगर वह भी विफल हो तो आपको बताती है।
- **यहाँ केवल CashPilotClub ही आपके प्रदाता खातों से बैलेंस पढ़ता है और इतिहास रखता है।** money4band 5.0.0 अपने कैटलॉग से अनुमान दिखाता है, आपके खातों से नहीं। बाकी हर प्रदाता के डैशबोर्ड से लिंक करते हैं।
- **यहाँ केवल CashPilotClub ही ऐसा open-source प्रोजेक्ट है जिसमें कई सर्वरों के लिए एक UI है।** IGM का README फ़्लीट प्रबंधन का दावा करता है, पर वह कोड उसके closed binary में है।
- **CashPilotClub (v1.70.0 से) और IGM (3.0.0-beta.10 से, 2026-12-04) कमाई ऐप कंटेनरों को डिफ़ॉल्ट रूप से आपके LAN से दूर रखते हैं, कुछ सीमाओं के साथ।** IGM में यह डिफ़ॉल्ट नए इंस्टॉल पर और उन इंस्टॉल पर लागू होता है जिनमें अभी कोई IGM ऐप नहीं है। जो इंस्टॉल पहले से IGM ऐप चलाता है, उसमें यह तब तक बंद रहता है जब तक आप IGM Guard चालू नहीं करते ([रिलीज़ नोट्स][igm-release], [कोड][igm-guard-mode])। CashPilotClub में यह नए इंस्टॉल पर और उन अपग्रेड किए गए इंस्टॉल पर चालू है जिनका कोई कमाई ऐप Docker के डिफ़ॉल्ट bridge पर नहीं है। जिस अपग्रेड किए गए इंस्टॉल के कमाई ऐप पहले से उस bridge पर हैं, वह उन्हें तब तक वहीं रखता है जब तक आप पृथक्करण चालू नहीं करते, और `CASHPILOT_CONTAINER_NETWORK` में आपके बताए नेटवर्क को CashPilotClub से कोई सुरक्षा घेरा नहीं मिलता ([पृथक्करण](isolation.md#modes))। 2.0.7 से Mysterium भी सुरक्षा घेरे के पीछे चलता है; 2.0.6 तक डिप्लॉय किया गया नोड, बिना सुरक्षा घेरे के, तब तक होस्ट के नेटवर्क पर रहता है जब तक आप उसे फिर से डिप्लॉय नहीं करते ([Mysterium सुरक्षा घेरे के पीछे](mysterium-fence.md))।
- **यहाँ का हर दूसरा प्रोजेक्ट अब भी IPRoyal Pawns शुरू करता है, जिसने 2026 में बैंडविड्थ साझा करना बंद कर दिया ([Pawns][pawns-end])।** IGM अब भी 5 बंद हो चुके प्रदाता देता है, InternetIncome 4, money4band 5.0.0 3 (5.1.2 में 1), CashFactory 2 और HA add-ons 1 ([नीचे की पंक्ति](#side-by-side))। CashPilotClub अपने कैटलॉग की देखभाल करता है: यह जिस भी प्रदाता को बंद चिह्नित करता है, उसे छिपा देता है और उसे डिप्लॉय करने से मना करता है। [बंद हो चुकी सेवाएँ](discontinued-services.md) पेज उनमें से ज़्यादातर का कारण बताता है। एक साप्ताहिक जाँच ऐसे प्रदाता लिंक खोजती है जिन्होंने काम करना बंद कर दिया है ([workflow][cp-liveness])।

## आमने-सामने { #side-by-side }

CashPilotClub का कॉलम `main` पर मौजूदा कैटलॉग के बारे में है, किसी रिलीज़ के बारे में नहीं: इसकी संख्याएँ कैटलॉग से स्वचालित रूप से बनाई जाती हैं, इसलिए दो रिलीज़ के बीच वे ऐसे कोड के बारे में हो सकती हैं जो अभी रिलीज़ नहीं हुआ है। इसका हर सेल छोटा है, और विवरण व कोड के लिंक [तालिका के नीचे के नोट्स](#cashpilot-notes) में हैं। बाकी कॉलम ऊपर की तालिका के commits के बारे में हैं।

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA add-ons |
|---|---|---|---|---|---|---|
| यह कितने ऐप शुरू कर सकता है (देखें [हमने कैसे गिना](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> वर्कर चलाता है, साथ में [कस्टम इमेज](custom-services.md); कुल <!-- n:live -->63<!-- /n --> पर नज़र | 15 ([कैटलॉग][m4b-catalog])। README 35 कहता है, जिसमें community और हटाए गए ऐप [शामिल हैं][m4b-readme-35] | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([compose फ़ाइल][cf-compose]) | 10 ([add-on फ़ोल्डर][ha-tree]) |
| बंद हो चुके प्रदाता जिन्हें यह अब भी शुरू करता है (देखें [हमने कैसे गिना](#how-we-counted)) | कोई नहीं। बंद, ख़राब या हटाया गया चिह्नित प्रदाता छिपा दिया जाता है और डिप्लॉय के समय मना कर दिया जाता है ([कोड][cp-undeployable]) | 15 में से 3: IPRoyal Pawns, BearShare और PacketShare ([कैटलॉग][m4b-catalog])। रिलीज़ 5.1.2 ने BearShare और PacketShare हटा दिए और अब भी Pawns शुरू करता है ([5.1.2][m4b-512-pawns]) | `apps.json` के 20 में से 5: Pawns, Peer2Profit, SpeedShare, GagaNode और WizardGain ([apps][igm-apps])। इसकी compose फ़ाइलें अब भी BearShare और PacketShare को भी परिभाषित करती हैं, कुल 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 25 में से 4: Pawns, PacketShare, Peer2Profit और WizardGain ([script][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain])। इसका Depin ब्लॉक Gradient में भी लॉग इन करता है, जिसके नोड इनाम अगस्त 2025 में ख़त्म हो गए ([script][ii-depin]) | 11 में से 2: Pawns और Peer2Profit ([compose][cf-dead]) | 10 में से 1: Pawns ([add-on][ha-pawns]) |
| इसे कैसे इंस्टॉल करें | Docker Compose: एक UI, और हर सर्वर पर एक वर्कर ([फ़्लीट](fleet.md)) | Python CLI या पहले से बना binary जो compose फ़ाइल लिखता है ([रिलीज़][m4b-tree]) | `curl \| sh` installer ([README][igm-install]) जो एक closed binary डाउनलोड करता है, जिसे केवल उसी रिलीज़ की SHA256SUMS फ़ाइल से जाँचा जाता है ([installer][igm-installer-sums]) | 1,788 लाइनों की एक bash script जो `sudo docker run` चलाती है ([script][ii-script]) | एक स्थिर compose फ़ाइल और sudo से चलाई जाने वाली `setup.sh` ([setup][cf-setup]) | एक Home Assistant add-on रिपॉज़िटरी; Home Assistant OS या Supervised चाहिए |
| कई सर्वर, एक दृश्य | हाँ ([फ़्लीट](fleet.md)) | नहीं, हर डिवाइस पर एक stack | README हाँ का दावा करता है, closed binary में ([README][igm-features]) | नहीं | नहीं | नहीं |
| कई प्रॉक्सी या IP | हाँ, SOCKS5, HTTP CONNECT या Tailscale exit-node प्रॉक्सी के ज़रिए ([प्रॉक्सी कॉपी](proxies.md), [नोट्स](#cashpilot-notes)) | हाँ ([README][m4b-features], [कोड][m4b-multiproxy]) | हाँ ([README][igm-features], [compose][igm-proxy]) | हाँ, इसकी मुख्य सुविधा ([README][ii-readme-top]) | नहीं | नहीं |
| कमाई | <!-- n:collectors -->21<!-- /n --> कलेक्टर आपके प्रदाता खातों से बैलेंस पढ़ते हैं और इतिहास रखते हैं | कैटलॉग की सीमाओं से अनुमान, खाते का डेटा नहीं ([कोड][m4b-earnings]) | scripts में कुछ नहीं मिला | कुछ नहीं | कुछ नहीं | कुछ नहीं |
| भुगतान | बैलेंस गिरने पर भुगतान का सुझाव देता है, और आपकी पुष्टि के बाद उसे दर्ज करता है ([schema][cp-payouts]) | कुछ नहीं | कुछ नहीं | कुछ नहीं | कुछ नहीं | कुछ नहीं |
| दैनिक इनाम क्लेम करना | नहीं | हाँ, sidecars ([README][m4b-features]) | हाँ ([README][igm-features], [compose][igm-sidecars]) | नहीं | नहीं | नहीं |
| सहेजे गए क्रेडेंशियल | UI के डेटाबेस में एन्क्रिप्टेड (Fernet)। v3.1.0 से कुंजी डेटा फ़ोल्डर के बाहर रह सकती है, Docker secret के रूप में या किसी secret manager से ([नोट्स](#cashpilot-notes)) | एन्क्रिप्टेड (Fernet); कुंजी फ़ाइल डेटा डायरेक्टरी में रहती है ([कोड][m4b-crypto]) | एन्क्रिप्टेड (openssl के साथ AES-256); कुंजी फ़ाइल vault के बगल में रहती है ([कोड][igm-encryptor]) | `properties.conf` में सादा टेक्स्ट; कुछ पासवर्ड `docker run` arguments के रूप में दिए जाते हैं ([script][ii-password-arg]) | `.env` में सादा टेक्स्ट ([फ़ाइल][cf-env]) | Add-on विकल्प, जिन्हें Supervisor `/data/options.json` में रखता है ([HA docs][ha-options]) |
| कमाई ऐप कंटेनर की सेटिंग्स | कैटलॉग जो capabilities देता है उन्हें छोड़कर बाकी हटाई जाती हैं; `no-new-privileges`, pids की सीमा; privileged मना ([नोट्स](#cashpilot-notes)) | हर non-privileged सेवा पर `no-new-privileges` ([कोड][m4b-nnp]); प्रॉक्सी कंटेनर `NET_ADMIN` के साथ privileged है ([template][m4b-tun]) | ऐप सेवाओं पर कुछ सेट नहीं; Mysterium को `NET_ADMIN` मिलता है ([compose][igm-hosting-myst]); प्रॉक्सी कंटेनर को `NET_ADMIN` मिलता है, `no-new-privileges` और pids की सीमा के साथ ([compose][igm-proxy]) | Ebesucher `seccomp=unconfined` के साथ चलता है ([script][ii-seccomp]); प्रॉक्सी कंटेनरों और Mysterium को `NET_ADMIN` मिलता है | कुछ सेट नहीं | कोई add-on privileged, host network या Docker API तक पहुँच नहीं माँगता ([उदाहरण config][ha-config]) |
| Docker socket किसमें माउंट होता है | socket proxy, जो हर कॉल को छानता है, और पुराने इंस्टॉल को स्थानांतरित करते समय एक बार चलने वाला कंटेनर ([नोट्स](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | IGM Guard चालू होने पर, जो नए इंस्टॉल का डिफ़ॉल्ट है: एक internal network पर socket proxy (sockguard), जिसे Watchtower कॉल करता है ([compose][igm-sockguard])। अगर यह बदलाव विफल हो, तो IGM यह बताता है और Watchtower के पास raw socket बना रहता है ([कोड][igm-guard-switch])। Guard बंद होने पर: Watchtower, raw socket के साथ ([compose][igm-watchtower-raw])। Watchtower का root filesystem केवल-पढ़ने के मोड में है और यह `no-new-privileges` सेट करता है ([compose][igm-watchtower]) | चार restart सहायक कंटेनर ([script][ii-sock-helper]) और Watchtower ([script][ii-watchtower]) | Portainer, सभी interfaces पर पोर्ट 8000, 9000 और 9443 पर प्रकाशित ([compose][cf-portainer]), और दो Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | कुछ नहीं |
| इमेज टैग | कैटलॉग की हर कमाई ऐप इमेज जिसे वर्कर डिप्लॉय कर सकता है (<!-- n:docker -->31<!-- /n --> में से <!-- n:digest_pinned -->31<!-- /n -->) digest से पिन है, और एक test इसकी जाँच करता है ([test][cp-pin-test])। [कस्टम सेवा](custom-services.md) बिना digest वाला टैग इस्तेमाल कर सकती है | सभी 15 ऐप इमेज `:latest` इस्तेमाल करती हैं ([उदाहरण][m4b-image]); प्रॉक्सी कंटेनर v2.6.0 पर पिन, Watchtower `:1` पर | ज़्यादातर कोई टैग नहीं, इसलिए Docker `latest` इस्तेमाल करता है ([compose][igm-hosting])। कुछ ऐप को `apps.json` से टैग मिलता है, जैसे हर प्लेटफ़ॉर्म पर EarnApp का `:alpine` और Traffmonetizer के ARM टैग ([apps][igm-apps]) | ज़्यादातर `:latest` ([उदाहरण][ii-seccomp]); EarnApp `:lite`, amd64 पर प्रॉक्सी के साथ Honeygain 0.6.6 पर पिन ([script][ii-honeygain]), ARM पर Traffmonetizer के हर arch के टैग; Watchtower `:nightly` | `:latest` या कोई टैग नहीं, EarnApp `:lite` को छोड़कर ([compose][cf-compose]) | हर add-on का एक संस्करण, जिसे एक दैनिक CI job बढ़ाता है ([workflow][ha-bump], [उदाहरण][ha-dockerfile]) |
| ऐप इमेज के अपडेट | v3.2.1 से, एक दैनिक जाँच जिसे आप हर फ़्लीट, मशीन या ऐप के लिए सेट करते हैं: बंद, केवल सूचना, या स्वचालित अपडेट। नए इंस्टॉल स्वचालित अपडेट पर शुरू होते हैं, अपग्रेड किए गए इंस्टॉल बंद पर। digest से पिन की गई इमेज छोड़ दी जाती हैं। जो नया कंटेनर 2 मिनट के भीतर विफल होता है, उसकी जगह पुराना कंटेनर लगा दिया जाता है, और अगर पुराना शुरू नहीं होता तो आपको बताया जाता है ([इमेज अपडेट](image-updates.md), [कोड][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | हर 4 घंटे में Watchtower ([compose][igm-watchtower]) | दिन में एक बार Watchtower, अगर आप इसे चालू करें ([script][ii-watchtower]) | दो Watchtower, हर एक एक ही ऐप तक सीमित, PacketStream ([compose][cf-watchtower-ps]) और EarnFM ([compose][cf-watchtower-efm]); बाकी 9 ऐप अपडेट नहीं होते | Home Assistant के add-on अपडेट |
| LAN पृथक्करण | नए Docker इंस्टॉल पर डिफ़ॉल्ट रूप से चालू, Podman पर नहीं ([पृथक्करण](isolation.md#lan-isolation-by-default), [नोट्स](#cashpilot-notes)) | अपना bridge subnet ([config][m4b-subnet]), जो LAN को नहीं रोकता | IGM Guard, 3.0.0-beta.10 से नए इंस्टॉल पर डिफ़ॉल्ट रूप से चालू। एक firewall तालिका निजी सीमाओं, tailnet की सीमा, link-local metadata और होस्ट को जाने वाले ट्रैफ़िक को गिरा देती है ([कोड][igm-guard])। जो इंस्टॉल पहले से IGM ऐप चलाता है, उसमें यह तब तक बंद रहता है जब तक आप इसे चालू नहीं करते ([कोड][igm-guard-mode], [रिलीज़ नोट्स][igm-release]) | कुछ नहीं मिला | कुछ नहीं मिला | कुछ नहीं मिला |
| ARM | arm64 UI और वर्कर, हर डिप्लॉय से पहले प्लेटफ़ॉर्म की जाँच के साथ ([ARM](arm.md)) | arm64 और armv7 binaries ([रिलीज़][m4b-release]) | README amd64 और arm64, सीमाओं के साथ arm32 का दावा करता है, और QEMU सेट करता है ([README][igm-arch]) | केवल amd64 वाली इमेज के लिए binfmt emulation चाहिए ([README][ii-arm]) | README कहता है कि यह Raspberry Pi पर काम नहीं करता ([README][cf-raspberry]) | हर add-on के हिसाब से; ProxyRack केवल amd64 है ([config][ha-proxyrack]) |
| UI | वेब UI, साथ में Desktop, Android, MCP और Home Assistant clients | CLI, मेनू और एक स्थानीय वेब डैशबोर्ड जो डिफ़ॉल्ट रूप से 127.0.0.1 से बँधा है ([कोड][m4b-bind]) | CLI, मेनू, और README के अनुसार पोर्ट 4747 पर एक वेब UI जो LAN पर पहुँच में है ([README][igm-webui]) | कुछ नहीं, एक script | पोर्ट 80 पर एक bookmarks पेज और Portainer ([README][cf-ui]) | Home Assistant का add-on पैनल |
| सबसे नया रिलीज़ | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20। यह पेज 5.0.0 की तुलना करता है | 3.0.0-beta.10, 2026-12-04 | कोई संस्करण वाला रिलीज़ नहीं | v1.10, 2024-07-17 | 2.0.10, 2026-11-17। यह पेज 2.0.6 की तुलना करता है |
| ऐप के अलावा बाहर जाने वाली कॉल | update जाँच, सार्वजनिक IP की पहचान, विनिमय दरें और ऑन-चेन बैलेंस ([नोट्स](#cashpilot-notes)) | अपनी update जाँच के लिए GitHub releases ([कोड][m4b-updater]); इमेज टैग जाँचने के लिए Docker Hub और ghcr.io ([कोड][m4b-registry]); जब आप IP जाँच चलाते हैं, तो आपके सार्वजनिक IP के लिए `api.ipify.org`, `ifconfig.me` या `icanhazip.com` और IP scores के लिए सादे HTTP पर `ip-api.com` ([कोड][m4b-ipscore]) | GitHub releases ([कोड][igm-version]); आपके सार्वजनिक IP के लिए `api.ipify.org`, `ifconfig.me` या `icanhazip.com` ([कोड][igm-ifconfig]); IP scores के लिए सादे HTTP पर `ip-api.com` ([कोड][igm-ipscore])। closed binary की जाँच नहीं हुई | कुछ नहीं मिला | कुछ नहीं मिला | कुछ नहीं मिला |

### CashPilotClub के कॉलम पर नोट्स { #cashpilot-notes }

- **कई प्रॉक्सी या IP।** v1.69.0 से CashPilotClub किसी वर्कर पर पहले से डिप्लॉय की गई सेवा की अतिरिक्त कॉपियाँ चलाता है, हर एक अपने प्रॉक्सी के ज़रिए। SOCKS5 और HTTP CONNECT केवल TCP ले जाते हैं: टनल प्रॉक्सी के पोर्ट पर केवल TCP बाहर जाने देता है, इसलिए SOCKS5 UDP relays गिरा दिए जाते हैं। Tailscale exit node UDP भी ले जाता है। कमाई ऐप एक टनल कंटेनर का network namespace साझा करता है ([कोड][cp-proxy-deploy])। वह namespace केवल loopback, टनल और प्रॉक्सी से टनल के अपने कनेक्शन को बाहर जाने देता है: उसके पते और पोर्ट पर TCP, या tailscaled के चिह्नित packets ([टनल firewall][cp-tunnel-fw])। v3.2.1 से, जिस कॉपी के पास `NET_ADMIN`, `NET_RAW` या `/dev/net/tun` है, उसे एक internal network पर अपना अलग namespace मिलता है, जिससे बाहर निकलने का एकमात्र रास्ता एक gate है। gate ये नियम अपने namespace में लागू करता है, कॉपी की पहुँच से बाहर ([अलग किए गए टनल](proxies.md#copies-that-need-net_admin-or-net_raw))। इसलिए बंद पड़ा प्रॉक्सी कमाई ऐप का ट्रैफ़िक लीक होने देने के बजाय उसे रोक देता है ([यह कैसे काम करता है](proxies.md#how-it-works))। कोई सेवा प्रॉक्सी के ज़रिए नहीं चल सकती जब उसे host networking, प्रकाशित पोर्ट, GPU, `/dev/net/tun` के अलावा कोई host device, या `SYS_ADMIN` चाहिए, या जब उसकी शर्तें प्रॉक्सी या कंटेनर को मना करती हैं। कोई कॉपी मूल सेवा के साथ host फ़ोल्डर भी साझा नहीं कर सकती। v3.2.1 से, `NET_ADMIN`, `NET_RAW` और `/dev/net/tun` तब चलते हैं जब स्वामी हर एक पर टिक लगाता है; पहले हर एक मना था। जिस सेवा की शर्तें खाता निलंबित कर सकती हैं (Honeygain), वह पहले चलती थी, और अब उसे भी टिक चाहिए। इसलिए v3.2.1 से <!-- n:docker -->31<!-- /n --> कमाई ऐप में से <!-- n:noproxy -->15<!-- /n --> केवल सर्वर के अपने IP से कमाती हैं ([क्या नहीं चल सकता](proxies.md#what-cannot-run-through-a-proxy))।
- **कमाई।** कुछ कलेक्टरों को आपके ब्राउज़र से कॉपी किया गया cookie या टोकन चाहिए, और उनमें से कुछ की अवधि ख़त्म होती है। हर सेवा की गाइड बताती है कि कौन-से।
- **सहेजे गए क्रेडेंशियल।** डिफ़ॉल्ट रूप से UI एन्क्रिप्शन कुंजी फ़ाइल को डेटाबेस वाले उसी डेटा वॉल्यूम में रखता है ([कोड][cp-fernet])। v3.1.0 से, `CASHPILOT_ENCRYPTION_KEY_FILE` कुंजी को उससे बाहर ले जाता है, उदाहरण के लिए किसी Docker secret या secret manager में। तब UI ऐसी कुंजी पर शुरू होने से मना कर देता है जो सहेजे गए क्रेडेंशियल में से किसी को भी डिक्रिप्ट नहीं करती ([गाइड](encryption-key.md))। कमाई ऐप के क्रेडेंशियल हर वर्कर तक कंटेनर के एनवायरनमेंट वेरिएबल के रूप में पहुँचते हैं, इसलिए डिफ़ॉल्ट रूप से वे उस वर्कर के Docker config (`docker inspect`) में सादे टेक्स्ट में होते हैं। v3.1.0 से, `CASHPILOT_EARNER_SECRETS=file` के साथ, वर्कर ज़्यादातर कैटलॉग कमाई ऐप के पासवर्ड उस config से बाहर रखता है ([गाइड](earner-secrets.md))।
- **कमाई ऐप कंटेनर की सेटिंग्स।** वर्कर हर capability हटाता है, फिर वही वापस जोड़ता है जो कैटलॉग उस सेवा के लिए बताता है। यह `no-new-privileges` और pids की सीमा सेट करता है, और privileged कंटेनरों को मना करता है ([कोड][cp-hardening], [कोड][cp-privileged], [सुरक्षा डिफ़ॉल्ट](security-defaults.md))। Mysterium सुरक्षा घेरे वाले bridge पर अपने network namespace में `NET_ADMIN`, `SETUID` और `SETGID` के साथ, digest से पिन की गई इमेज पर चलता है ([कैटलॉग][cp-myst])। एक वैकल्पिक gVisor runtime user space में चलने वाला kernel जोड़ सकता है ([runtimes](security-defaults.md#container-runtimes-gvisor-where-it-works))।
- **Docker socket।** v1.71.0 से वर्कर के पास कोई socket नहीं है। socket proxy उसे रखता है: `drumsergio/cashpilot-socket-proxy`, जिसकी इमेज में sockguard policy पहले से शामिल है ([compose][cp-sock])। असली नियंत्रण इसकी छनाई है। इसका `:ro` माउंट नियंत्रण नहीं है, क्योंकि Unix socket का केवल-पढ़ने वाला bind भी पूरी Docker API की अनुमति देता है। वर्कर को एक छनी हुई कॉपी मिलती है जो privileged कंटेनरों, `/` या socket के bind, और कैटलॉग से बाहर की capabilities या devices को मना करती है ([socket proxy](security-defaults.md#docker-socket-proxy))। किसी कमाई ऐप को socket कभी नहीं मिलता ([कोड][cp-mounts])। sockguard 2.4.10 से proxy सूचीबद्ध host path को केवल उसी path के रूप में bind करता है, इसलिए किसी अनुमत फ़ोल्डर में रखा गया symlink कहीं नहीं ले जाता, और v4.0.2 से `cashpilot-socket-proxy` शुरू होते समय `CASHPILOT_PROXY_BIND_MOUNTS` और `CASHPILOT_COMPOSE_DIR` में एक-दूसरे के अंदर आने वाले paths को मना करता है ([विवरण](security-defaults.md#docker-socket-proxy))। TrueNAS और Cosmos की listings, और proxy template से पहले इंस्टॉल किया गया Unraid वर्कर, अब भी वर्कर में raw socket माउंट करते हैं ([app stores](app-stores.md))।
- **LAN पृथक्करण।** v1.70.0 से डिफ़ॉल्ट रूप से चालू, नए इंस्टॉल पर और उन अपग्रेड किए गए इंस्टॉल पर जिनका कोई कमाई ऐप Docker के डिफ़ॉल्ट bridge पर नहीं है। वर्कर कमाई ऐप को अपने bridge पर रखता है और उसके लिए एक firewall तालिका लिखता है ([कोड][cp-fence])। तालिका निजी सीमाएँ, tailnet की सीमा, cloud metadata, होस्ट के जुड़े subnets और खुद होस्ट को गिरा देती है। सार्वजनिक IP की पहचान चालू हो तो यह घर का सार्वजनिक IP भी गिरा देती है ([पृथक्करण](isolation.md#lan-isolation-by-default))। जिस अपग्रेड किए गए इंस्टॉल के कमाई ऐप पहले से डिफ़ॉल्ट bridge पर हैं, वह तब तक वहीं रहता है जब तक आप **Turn on isolation** (पृथक्करण चालू करें) नहीं दबाते। `CASHPILOT_ISOLATION=off` इसे बंद करता है। `CASHPILOT_CONTAINER_NETWORK` सेट होने पर CashPilotClub उस नेटवर्क के लिए कोई सुरक्षा घेरा नहीं लिखता, और firewall नियम आपके हाथ में होते हैं। Podman पर कोई सुरक्षा घेरा नहीं है, और फ़्लीट पेज यह बताता है ([मोड](isolation.md#modes), [कोड][cp-fence-mode])। 2.0.7 से Mysterium भी सुरक्षा घेरे में है। 2.0.6 तक डिप्लॉय किया गया नोड तब तक होस्ट के नेटवर्क पर रहता है जब तक आप उसे फिर से डिप्लॉय नहीं करते ([Mysterium सुरक्षा घेरे के पीछे](mysterium-fence.md))। एक जाँच दिखाती है कि कमाई ऐप कहाँ तक पहुँच सकते हैं ([जाँच](isolation-check.md))।
- **बाहर जाने वाली कॉल।** ऐप के अलावा, CashPilotClub इन्हें कॉल करता है:
    - GitHub releases, दिन में एक बार, अपनी update जाँच के लिए (`CASHPILOT_UPDATE_CHECK=off` इसे रोकता है, [कोड][cp-update])।
    - `api.ipify.org`, `ifconfig.me` या `icanhazip.com`, हर वर्कर से घंटे में एक बार, उसके सार्वजनिक IP के लिए (`CASHPILOT_EGRESS_DETECT=off` इसे रोकता है, [कोड][cp-egress])।
    - CoinGecko और Frankfurter, विनिमय दरों के लिए ([कोड][cp-rates])।
    - mempool.space, api.kaspa.org और सार्वजनिक Ethereum, Ethereum Classic, Polygon और Solana RPC नोड, [ऑन-चेन बैलेंस](onchain.md) के लिए।
    - iptoasn.com, CashPilotClub की नेटवर्क-नाम तालिका के लिए, हफ़्ते में ज़्यादा से ज़्यादा एक बार, जब किसी वर्कर पर [गतिविधि](activity.md#network-names-and-countries) चालू हो या IP जाँच बंद न हो ([कोड][cp-ipgeo])।
    - GitHub (raw.githubusercontent.com), check.torproject.org और spamhaus.org, [IP गुणवत्ता](ip-quality.md) की सूचियों के लिए, दिन में ज़्यादा से ज़्यादा एक बार (Tor सूची हर 6 घंटे में)। कोई निकास IP नहीं भेजा जाता। सेटिंग्स → IP जाँच → बंद इन्हें रोकता है।
    - proxycheck.io, api.ipapi.is और api.abuseipdb.com, केवल तब जब स्वामी IP जाँच को ऑनलाइन पर सेट करता है। हर एक को वह निकास IP मिलता है जिसकी वह जाँच करता है ([IP गुणवत्ता](ip-quality.md#the-online-services))।
    - हर प्रदाता, कलेक्टरों के लिए।

    डैशबोर्ड अपने fonts और Chart.js खुद देता है, इसलिए पेज देखने पर किसी CDN को कॉल नहीं जाती।

हमने जो कोड पढ़ा, उसमें कोई भी प्रोजेक्ट उपयोग की telemetry नहीं भेजता। IGM का closed binary पढ़ा नहीं जा सका।

यहाँ का हर प्रोजेक्ट ऐप के क्रेडेंशियल कंटेनरों को एनवायरनमेंट वेरिएबल के रूप में देता है, और InternetIncome कुछ को कमांड arguments के रूप में भी देता है, इसलिए ऐप चलाने वाले होस्ट पर वे Docker के कंटेनर config (`docker inspect` में `Env` और `Args`) में सादे टेक्स्ट में होते हैं, जिन्हें Docker तक पहुँच वाला कोई भी पढ़ सकता है। v3.1.0 से CashPilotClub चाहें तो ज़्यादातर कैटलॉग कमाई ऐप के पासवर्ड उससे बाहर रख सकता है (CashPilotClub के नोट्स देखें)। "सहेजे गए क्रेडेंशियल" वाली पंक्ति केवल सहेजी गई कॉपी के बारे में है।

## हमने कैसे गिना { #how-we-counted }

- **CashPilotClub.** कैटलॉग की वे सेवाएँ जिनकी स्थिति active या beta है और जिनकी Docker इमेज है, GPU कंप्यूट या माइनिंग pools को छोड़कर। इस पेज की संख्या `cashpilot-tools-catalog generate-readme-tables` से आती है, और अगर यह अलग हो जाए तो CI विफल होता है।
- **money4band 5.0.0.** `config/catalog/supported/` में हर ऐप की एक JSON फ़ाइल: 15। README के "35 apps" में community कैटलॉग भी गिना गया है, जो डिफ़ॉल्ट रूप से बंद है ([config][m4b-community]), बिना Docker इमेज वाले ऐप भी, और हटाए गए ऐप भी।
- **IGM.** `apps.json` में एंट्रियाँ: 20, सभी चालू। प्रॉक्सी कंटेनर, Watchtower और claim sidecars नहीं गिने गए।
- **InternetIncome.** `internetIncome.sh` में हर `# Starting ... container` comment ब्लॉक, प्रॉक्सी और Watchtower ब्लॉक को छोड़कर: 26। Ebesucher के Chrome और Firefox ब्लॉक एक ही ऐप हैं, और EarnFM और EarnFM Fleetshare भी, जो एक ही EarnFM खाता इस्तेमाल करते हैं। Depin extensions ब्लॉक Grass और Gradient शुरू करता है ([script][ii-depin]), यानी दो ऐप। कुल 25। README की तालिका 30 ऐप सूचीबद्ध करती है, जिनमें से कुछ का केवल साइन अप लिंक है।
- **CashFactory.** `docker-compose.yml` में कमाई वाली सेवाएँ: 11। Portainer, वेब सर्वर और दो Watchtower नहीं गिने गए। एक सेवा comment करके बंद की गई है।
- **HA add-ons.** config फ़ाइल वाले add-on फ़ोल्डर: 10। नौ `config.yaml` इस्तेमाल करते हैं और EarnFM `config.yml` इस्तेमाल करता है ([EarnFM][ha-earnfm])।
- **बंद हो चुके प्रदाता।** कोई प्रदाता तब बंद गिना जाता है जब हमारा [बंद हो चुकी सेवाएँ](discontinued-services.md) पेज उसे बंद बताता है। Pawns भी गिना जाता है: उसका अपना पेज कहता है कि वह अब बैंडविड्थ साझा करने की सुविधा नहीं देता ([Pawns][pawns-end])। हमने हर सूची 2026-12-09 को जाँची।

हमने यह नहीं जाँचा कि हर सूची का हर ऐप अब भी भुगतान करता है या नहीं।

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
