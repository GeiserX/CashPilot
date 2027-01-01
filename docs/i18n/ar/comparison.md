---
source_hash: db2bae11fa9c
---
# مقارنة CashPilotClub بغيره { #how-cashpilot-compares }

تقارن هذه الصفحة CashPilotClub بالمشاريع المفتوحة الأخرى التي تشغّل عدة تطبيقات للدخل السلبي في Docker. فحصنا كل مشروع في 2026-12-09: أحدث commit وأحدث إصدار فيه، ونجومه، والمزوّدين المتوقفين الذين لا يزال يشغّلهم. وأعدنا في ذلك اليوم أيضًا قراءة كل خلية تخص IGM وCashFactory. ويصف عمودا money4band وإضافات HA الإصدارين المذكورين أدناه، اللذين قرأناهما في 2026-11-04. وقرأنا عمود CashPilotClub في 2026-11-28، وعمود InternetIncome في 2026-12-09. وكل خلية تتعلق بمشروع آخر ترتبط بالملف الذي جاءت منه، عند commit ثابت، حتى تستطيع التحقق بنفسك. إذا كانت خلية ما خاطئة أو قديمة، فيُرجى [فتح issue](https://github.com/GeiserX/CashPilot/issues).

## المشاريع المقارَنة { #projects-compared }

| المشروع | ما الذي فحصناه | النجوم في 2026-12-09 | الترخيص |
|---|---|---|---|
| [money4band][m4b-tree] | الإصدار 5.0.0، commit الوسم `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | الإصدار 3.0.0-beta.10، commit الوسم `79f0193` (2026-12-04)، إضافةً إلى ادعاءات README بشأن ملفه التنفيذي المغلق | 245 | احتكاري، [ترخيصه الخاص v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` عند `91c3389` (2026-12-07) | 259 | لا يوجد ملف LICENSE. يسمح [README][ii-license] بنسخ الأصل ويمنع توزيع نسخ معدّلة |
| [CashFactory][cf-tree] | `main` عند `0ff4bd0` (2025-04-08) | 410 | الملف [LICENSE][cf-license-file] هو GPL-3.0، لكن [README][cf-license] يمنع توزيع نسخ معدّلة |
| [home-assistant-passive-income][ha-tree] (إضافات HA) | الإصدار 2.0.6، `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | الكتالوج الحالي على `main`: الأرقام في عموده مولَّدة، لذلك تتغيّر مع كل تغيير في الكتالوج | 91 | GPL-3.0 |

كان لدى money4band خطّان من الكود عندما فحصناه. فرعه الافتراضي `main` (`3bfafb1`) كان يحتوي على كود الإصدارات 4.x، وكان الإصدار 5.0.0 مبنيًا من سجل منفصل. ومنذ ذلك الحين انتقل `main` إلى 5.x. فهو الآن عند `de001e9` (2026-11-23)، بعد ثلاثة commits من الإصدار 5.1.2. تقارن هذه الصفحة الإصدار 5.0.0.

واجهة الويب في IGM، وإدارة الأسطول، والملف التنفيذي للمثبّت مغلقة المصدر وليست في مستودعه. وحيث تعتمد خلية عليها، تقول "ادعاءات README" وترتبط بسطر README. وكل ما عدا ذلك في عمود IGM يأتي من سكربتات shell وملفات compose في المستودع.

المستبعَدة: لم يشهد [earning-machine](https://github.com/jf-m/earning-machine) و[passiveMachine](https://github.com/Xpl0itU/passiveMachine) أي commits منذ 2024. ولم يجد بحث في GitHub أي مشروع آخر يُصان ويشغّل أكثر من تطبيق واحد، بل صور حاويات لتطبيق واحد فقط.

## النسخة المختصرة { #short-version }

- **يستطيع InternetIncome وmoney4band وIGM، ومنذ الإصدار v1.69.0 CashPilotClub، الكسب على عناوين IP كثيرة عبر البروكسيات.** تشغّل المشاريع الثلاثة الأولى كل تطبيق مرة لكل بروكسي، والبروكسيات هي الميزة الرئيسية في InternetIncome. أما CashPilotClub فيشغّل نسخًا إضافية من خدمة منشورة بالفعل على عامل، كل منها عبر بروكسي SOCKS5 أو HTTP CONNECT أو عقدة خروج Tailscale ([النسخ عبر بروكسي](proxies.md)).
- **يشغّل InternetIncome خمسة وعشرين تطبيقًا، ويشغّل IGM عشرين، ويشغّل عامل CashPilotClub <!-- n:docker -->31<!-- /n -->.** يتتبّع CashPilotClub خدمات أكثر إجمالًا (<!-- n:live -->63<!-- /n -->) لأنه يتابع أيضًا خدمات إضافات المتصفح وسطح المكتب وGPU التي لا يشغّلها. ومنذ الإصدار v1.64.0 يستطيع أيضًا تشغيل أي صورة حاوية تسمّيها بوصفها [خدمة مخصصة](custom-services.md).
- **يطالب money4band وIGM بالمكافآت اليومية نيابةً عنك، ولا يفعل CashPilotClub ذلك.** يُبقي money4band وIGM صور التطبيقات محدّثة باستخدام Watchtower. في money4band، يحمل Watchtower مقبس Docker. وفي IGM، يمرّ عبر وكيل مقبس بمجرد أن يحوّله IGM Guard إليه، ويحمل المقبس عندما يكون Guard معطّلًا. ومنذ الإصدار v3.2.1 يملك CashPilotClub فحصًا يوميًا خاصًا به، عبر وكيل المقبس الخاص به. تتحدّث التثبيتات الجديدة من تلقاء نفسها، أما التثبيتات المرقّاة فتبدأ والفحص معطّل. ويتخطّى الفحص صور الحاويات المثبّتة ببصمة. وعندما يفشل بناء جديد، يشغّل الحاوية القديمة مجددًا، ويخبرك إذا فشل ذلك أيضًا.
- **CashPilotClub هو الوحيد هنا الذي يقرأ الأرصدة من حساباتك لدى المزوّدين ويحتفظ بسجل.** يعرض money4band 5.0.0 تقديرات من كتالوجه الخاص، لا من حساباتك. أما البقية فترتبط بلوحة تحكم كل مزوّد.
- **CashPilotClub هو الوحيد مفتوح المصدر هنا الذي يوفّر واجهة واحدة لخوادم كثيرة.** يدّعي README الخاص بـ IGM إدارة الأسطول، لكن ذلك الكود في ملفه التنفيذي المغلق.
- **يُبقي CashPilotClub (منذ الإصدار v1.70.0) وIGM (منذ الإصدار 3.0.0-beta.10، 2026-12-04) حاويات تطبيقات الربح بعيدة عن شبكتك المحلية افتراضيًا، مع حدود.** في IGM يشمل الوضع الافتراضي التثبيتات الجديدة والتثبيتات التي ليس فيها أي تطبيق IGM بعد. أما التثبيت الذي يشغّل تطبيقات IGM بالفعل فيبقى العزل فيه معطّلًا إلى أن تشغّل IGM Guard ([ملاحظات الإصدار][igm-release]، [الكود][igm-guard-mode]). وفي CashPilotClub يكون مفعّلًا للتثبيتات الجديدة وللتثبيتات المرقّاة التي لا يوجد فيها تطبيق ربح على الجسر الافتراضي لـ Docker. أما التثبيت المرقّى الذي تقع تطبيقات الربح فيه على ذلك الجسر بالفعل فيُبقيها هناك إلى أن تشغّل العزل، والشبكة التي تسمّيها في `CASHPILOT_CONTAINER_NETWORK` لا تحصل على أي حاجز من CashPilotClub ([العزل](isolation.md#modes)). ومنذ الإصدار 2.0.7 يعمل Mysterium خلف الحاجز أيضًا؛ أما العقدة المنشورة حتى الإصدار 2.0.6 فتبقى على شبكة المضيف، بلا حاجز، إلى أن تعيد نشرها ([Mysterium خلف الحاجز](mysterium-fence.md)).
- **لا يزال كل مشروع آخر هنا يشغّل IPRoyal Pawns، الذي أنهى مشاركة عرض النطاق في 2026 ([Pawns][pawns-end]).** لا يزال IGM يعرض 5 مزوّدين متوقفين، وInternetIncome يعرض 4، وmoney4band 5.0.0 يعرض 3 (1 في 5.1.2)، وCashFactory يعرض 2، وإضافات HA تعرض 1 ([الصف أدناه](#side-by-side)). أما CashPilotClub فيحتفظ بكتالوج تجري صيانته: يخفي كل مزوّد يصنّفه متوقفًا ويرفض نشره. وتذكر صفحة [الخدمات المتوقفة](discontinued-services.md) السبب لمعظمهم. ويبحث فحص أسبوعي عن روابط المزوّدين التي توقفت عن العمل ([سير العمل][cp-liveness]).

## جنبًا إلى جنب { #side-by-side }

يصف عمود CashPilotClub الكتالوج الحالي على `main`، لا إصدارًا بعينه: أرقامه مولَّدة من الكتالوج، لذلك قد تصف بين الإصدارات كودًا لم يُصدَر بعد. كل خلية فيه قصيرة، وتضم [الملاحظات أسفل الجدول](#cashpilot-notes) التفاصيل وروابط الكود. وتصف الأعمدة الأخرى الـ commits الواردة في الجدول أعلاه.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | إضافات HA |
|---|---|---|---|---|---|---|
| التطبيقات التي يستطيع تشغيلها (راجع [كيف أحصينا](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> يشغّلها العامل، إضافةً إلى [صور الحاويات المخصصة](custom-services.md)؛ و<!-- n:live -->63<!-- /n --> متتبَّعة إجمالًا | 15 ([الكتالوج][m4b-catalog]). يقول README إنها 35، وهذا الرقم [يشمل][m4b-readme-35] تطبيقات المجتمع والتطبيقات المُسقطة | 20 ([apps.json][igm-apps]) | 25 ([السكربت][ii-script]) | 11 ([ملف compose][cf-compose]) | 10 ([مجلدات الإضافات][ha-tree]) |
| المزوّدون المتوقفون الذين لا يزال يشغّلهم (راجع [كيف أحصينا](#how-we-counted)) | لا أحد. فالمزوّد المصنَّف متوقفًا أو معطوبًا أو مُسقطًا يُخفى ويُرفض عند النشر ([الكود][cp-undeployable]) | 3 من 15: IPRoyal Pawns وBearShare وPacketShare ([الكتالوج][m4b-catalog]). أسقط الإصدار 5.1.2 كلًّا من BearShare وPacketShare ولا يزال يشغّل Pawns ([5.1.2][m4b-512-pawns]) | 5 من الـ 20 في `apps.json`: Pawns وPeer2Profit وSpeedShare وGagaNode وWizardGain ([التطبيقات][igm-apps]). ولا تزال ملفات compose الخاصة به تعرّف أيضًا BearShare وPacketShare، أي 7 إجمالًا ([compose][igm-bearshare]، [compose][igm-packetshare]) | 4 من 25: Pawns وPacketShare وPeer2Profit وWizardGain ([السكربت][ii-pawns]، [2][ii-packetshare]، [3][ii-p2p]، [4][ii-wizardgain]). وتسجّل كتلة Depin فيه الدخول أيضًا إلى Gradient، الذي انتهت مكافآت عُقده في أغسطس 2025 ([السكربت][ii-depin]) | 2 من 11: Pawns وPeer2Profit ([compose][cf-dead]) | 1 من 10: Pawns ([الإضافة][ha-pawns]) |
| طريقة التثبيت | Docker Compose: واجهة واحدة، إضافةً إلى عامل على كل خادم ([الأسطول](fleet.md)) | واجهة سطر أوامر Python أو ملف تنفيذي جاهز يكتب ملف compose ([الإصدار][m4b-tree]) | مثبّت `curl \| sh` ([README][igm-install]) ينزّل ملفًا تنفيذيًا مغلقًا، ولا يُتحقق منه إلا مقابل ملف SHA256SUMS من الإصدار نفسه ([المثبّت][igm-installer-sums]) | سكربت bash واحد من 1,788 سطرًا يستدعي `sudo docker run` ([السكربت][ii-script]) | ملف compose ثابت إضافةً إلى `setup.sh` يُشغَّل بـ sudo ([الإعداد][cf-setup]) | مستودع إضافات Home Assistant؛ يحتاج إلى Home Assistant OS أو Supervised |
| خوادم كثيرة، عرض واحد | نعم ([الأسطول](fleet.md)) | لا، حزمة واحدة لكل جهاز | يدّعي README ذلك، في الملف التنفيذي المغلق ([README][igm-features]) | لا | لا | لا |
| بروكسيات أو عناوين IP كثيرة | نعم، عبر بروكسيات SOCKS5 أو HTTP CONNECT أو عقد خروج Tailscale ([النسخ عبر بروكسي](proxies.md)، [الملاحظات](#cashpilot-notes)) | نعم ([README][m4b-features]، [الكود][m4b-multiproxy]) | نعم ([README][igm-features]، [compose][igm-proxy]) | نعم، ميزته الرئيسية ([README][ii-readme-top]) | لا | لا |
| الأرباح | <!-- n:collectors -->21<!-- /n --> مُجمِّعًا تقرأ الأرصدة من حساباتك لدى المزوّدين وتحتفظ بسجل | تقديرات من نطاقات الكتالوج، لا بيانات الحساب ([الكود][m4b-earnings]) | لم نجد شيئًا في السكربتات | لا شيء | لا شيء | لا شيء |
| الدفعات | يقترح دفعة عندما ينخفض الرصيد، ويسجّلها بمجرد أن تؤكّدها ([المخطط][cp-payouts]) | لا شيء | لا شيء | لا شيء | لا شيء | لا شيء |
| المطالبة بالمكافآت اليومية | لا | نعم، بحاويات جانبية (sidecars) ([README][m4b-features]) | نعم ([README][igm-features]، [compose][igm-sidecars]) | لا | لا | لا |
| بيانات الاعتماد في حالة السكون | مشفّرة (Fernet) في قاعدة بيانات الواجهة. ومنذ الإصدار v3.1.0 يمكن أن يقع المفتاح خارج مجلد البيانات، بوصفه سر Docker (Docker secret) أو من مدير أسرار ([الملاحظات](#cashpilot-notes)) | مشفّرة (Fernet)؛ ويقع ملف المفتاح في مجلد البيانات ([الكود][m4b-crypto]) | مشفّرة (AES-256 باستخدام openssl)؛ ويقع ملف المفتاح بجانب الخزنة ([الكود][igm-encryptor]) | نص عادي في `properties.conf`؛ وتُمرَّر بعض كلمات المرور بوصفها وسائط لـ `docker run` ([السكربت][ii-password-arg]) | نص عادي في `.env` ([الملف][cf-env]) | خيارات الإضافة، يخزّنها Supervisor في `/data/options.json` ([وثائق HA][ha-options]) |
| إعدادات حاويات تطبيقات الربح | إسقاط الصلاحيات (capabilities) عدا ما يمنحه الكتالوج؛ و`no-new-privileges`، وحد لعدد العمليات (pids)؛ ورفض الوضع المميّز (privileged) ([الملاحظات](#cashpilot-notes)) | `no-new-privileges` على كل خدمة غير مميّزة ([الكود][m4b-nnp])؛ وحاوية البروكسي مميّزة مع `NET_ADMIN` ([القالب][m4b-tun]) | لا شيء مضبوط على خدمات التطبيقات؛ يحصل Mysterium على `NET_ADMIN` ([compose][igm-hosting-myst])؛ وتحصل حاوية البروكسي على `NET_ADMIN`، مع `no-new-privileges` وحد لعدد العمليات ([compose][igm-proxy]) | يعمل Ebesucher مع `seccomp=unconfined` ([السكربت][ii-seccomp])؛ وتحصل حاويات البروكسي وMysterium على `NET_ADMIN` | لا شيء مضبوط | لا تطلب أي إضافة الوضع المميّز أو شبكة المضيف أو الوصول إلى Docker API ([مثال إعدادات][ha-config]) |
| مقبس Docker مركّب في | وكيل المقبس، الذي يفلتر كل استدعاء، وحاوية تعمل مرة واحدة عندما تنقل تثبيتًا أقدم ([الملاحظات](#cashpilot-notes)) | Watchtower ([القالب][m4b-watchtower]) | مع تفعيل IGM Guard، وهو الوضع الافتراضي للتثبيتات الجديدة: وكيل مقبس (sockguard) على شبكة داخلية، يستدعيه Watchtower ([compose][igm-sockguard]). وإذا فشل ذلك التحويل، يخبرك IGM بذلك ويحتفظ Watchtower بالمقبس الخام ([الكود][igm-guard-switch]). ومع تعطيل Guard: ‏Watchtower، مع المقبس الخام ([compose][igm-watchtower-raw]). نظام الملفات الجذر لـ Watchtower للقراءة فقط، ويضبط `no-new-privileges` ([compose][igm-watchtower]) | أربع حاويات مساعدة لإعادة التشغيل ([السكربت][ii-sock-helper]) وWatchtower ([السكربت][ii-watchtower]) | Portainer، منشور على المنافذ 8000 و9000 و9443 على كل واجهات الشبكة ([compose][cf-portainer])، وحاويتا Watchtower ([compose][cf-watchtower-ps]، [compose][cf-watchtower-efm]) | لا شيء |
| وسوم صور الحاويات | كل صورة حاوية لتطبيق ربح في الكتالوج يستطيع العامل نشرها (<!-- n:digest_pinned -->31<!-- /n --> من <!-- n:docker -->31<!-- /n -->) مثبّتة ببصمة، ويتحقق من ذلك اختبار ([الاختبار][cp-pin-test]). ويمكن لـ[خدمة مخصصة](custom-services.md) أن تستخدم وسمًا بلا بصمة | كل صور التطبيقات الـ 15 تستخدم `:latest` ([مثال][m4b-image])؛ وحاوية البروكسي مثبّتة على v2.6.0، وWatchtower على `:1` | بلا وسم في الغالب، لذلك يستخدم Docker القيمة `latest` ([compose][igm-hosting]). وتحصل بضعة تطبيقات على وسم من `apps.json`، مثل `:alpine` لـ EarnApp على كل المنصات ووسوم ARM لـ Traffmonetizer ([التطبيقات][igm-apps]) | `:latest` في الغالب ([مثال][ii-seccomp])؛ وEarnApp على `:lite`، وHoneygain مثبّت على 0.6.6 عند تشغيله عبر بروكسي على amd64 ([السكربت][ii-honeygain])، وTraffmonetizer بوسوم لكل معمارية على ARM؛ وWatchtower على `:nightly` | `:latest` أو بلا وسم، باستثناء EarnApp على `:lite` ([compose][cf-compose]) | إصدار واحد لكل إضافة، تحدّثه مهمة CI يومية ([سير العمل][ha-bump]، [مثال][ha-dockerfile]) |
| تحديثات صور التطبيقات | منذ الإصدار v3.2.1، فحص يومي تضبطه لكل أسطول أو آلة أو تطبيق: معطّل، أو إشعار فقط، أو تحديث تلقائي. تبدأ التثبيتات الجديدة على التحديث التلقائي، والتثبيتات المرقّاة على التعطيل. وتُتخطّى صور الحاويات المثبّتة ببصمة. والحاوية الجديدة التي تفشل خلال دقيقتين تُستبدل بالقديمة، ويُبلَّغ إليك إذا لم تبدأ القديمة ([تحديثات صور الحاويات](image-updates.md)، [الكود][cp-image-updates]) | Watchtower ([القالب][m4b-watchtower]) | Watchtower كل 4 ساعات ([compose][igm-watchtower]) | Watchtower مرة يوميًا، إذا شغّلته ([السكربت][ii-watchtower]) | حاويتا Watchtower، كل منهما مقصورة على تطبيق واحد، PacketStream ([compose][cf-watchtower-ps]) وEarnFM ([compose][cf-watchtower-efm])؛ أما التطبيقات التسعة الأخرى فلا تُحدَّث | تحديثات الإضافات في Home Assistant |
| العزل عن الشبكة المحلية | مفعّل افتراضيًا لتثبيتات Docker الجديدة، لا على Podman ([العزل](isolation.md#lan-isolation-by-default)، [الملاحظات](#cashpilot-notes)) | شبكة فرعية خاصة لجسره ([الإعدادات][m4b-subnet])، لا تحجب الشبكة المحلية | IGM Guard، مفعّل افتراضيًا للتثبيتات الجديدة منذ الإصدار 3.0.0-beta.10. يُسقط جدول جدار حماية النطاقات الخاصة، ونطاق tailnet، والبيانات الوصفية على عناوين link-local، والحركة المتجهة إلى المضيف ([الكود][igm-guard]). أما التثبيت الذي يشغّل تطبيقات IGM بالفعل فيبقى معطّلًا فيه إلى أن تشغّله ([الكود][igm-guard-mode]، [ملاحظات الإصدار][igm-release]) | لم نجد شيئًا | لم نجد شيئًا | لم نجد شيئًا |
| ARM | واجهة وعامل بمعمارية arm64، مع فحص للمنصة قبل كل نشر ([ARM](arm.md)) | ملفات تنفيذية لـ arm64 وarmv7 ([الإصدار][m4b-release]) | يدّعي README دعم amd64 وarm64، وarm32 مع حدود، ويُعدّ QEMU ([README][igm-arch]) | يحتاج إلى محاكاة binfmt لصور الحاويات الخاصة بـ amd64 فقط ([README][ii-arm]) | يقول README إنه لا يعمل على Raspberry Pi ([README][cf-raspberry]) | حسب الإضافة؛ ProxyRack لـ amd64 فقط ([الإعدادات][ha-proxyrack]) |
| الواجهة | واجهة ويب، إضافةً إلى عملاء Desktop وAndroid وMCP وHome Assistant | واجهة سطر أوامر، وقوائم، ولوحة تحكم ويب محلية مربوطة بـ 127.0.0.1 افتراضيًا ([الكود][m4b-bind]) | واجهة سطر أوامر، وقوائم، وبحسب README واجهة ويب على المنفذ 4747 يمكن الوصول إليها من الشبكة المحلية ([README][igm-webui]) | لا شيء، مجرد سكربت | صفحة إشارات مرجعية على المنفذ 80 إضافةً إلى Portainer ([README][cf-ui]) | لوحة إضافات Home Assistant |
| أحدث إصدار | v3.6.0، 2026-12-08 | 5.1.2، 2026-11-20. تقارن هذه الصفحة 5.0.0 | 3.0.0-beta.10، 2026-12-04 | لا توجد إصدارات مرقّمة | v1.10، 2024-07-17 | 2.0.10، 2026-11-17. تقارن هذه الصفحة 2.0.6 |
| الاتصالات الصادرة بخلاف التطبيقات | فحص التحديثات، ومعرفة عنوان IP العام، وأسعار الصرف، والأرصدة على السلسلة ([الملاحظات](#cashpilot-notes)) | إصدارات GitHub، لفحص التحديثات ([الكود][m4b-updater])؛ وDocker Hub وghcr.io، لفحص وسوم صور الحاويات ([الكود][m4b-registry])؛ وعند تشغيل فحص IP، `api.ipify.org` أو `ifconfig.me` أو `icanhazip.com` لمعرفة عنوان IP العام و`ip-api.com` عبر HTTP العادي لتقييمات IP ([الكود][m4b-ipscore]) | إصدارات GitHub ([الكود][igm-version])؛ و`api.ipify.org` أو `ifconfig.me` أو `icanhazip.com` لمعرفة عنوان IP العام ([الكود][igm-ifconfig])؛ و`ip-api.com` عبر HTTP العادي لتقييمات IP ([الكود][igm-ipscore]). لم يُفحص الملف التنفيذي المغلق | لم نجد شيئًا | لم نجد شيئًا | لم نجد شيئًا |

### ملاحظات على عمود CashPilotClub { #cashpilot-notes }

- **بروكسيات أو عناوين IP كثيرة.** منذ الإصدار v1.69.0 يشغّل CashPilotClub نسخًا إضافية من خدمة منشورة بالفعل على عامل، كل منها عبر بروكسي خاص بها. لا ينقل SOCKS5 وHTTP CONNECT إلا TCP: لا يسمح النفق بالخروج إلا لحركة TCP إلى منفذ البروكسي، لذلك تُسقط مرحّلات UDP في SOCKS5. أما عقدة خروج Tailscale فتنقل UDP أيضًا. يتشارك تطبيق الربح نطاق أسماء الشبكة الخاص بحاوية نفق ([الكود][cp-proxy-deploy]). ولا يسمح نطاق الأسماء هذا بالخروج إلا لواجهة الاسترجاع المحلي والنفق واتصال النفق نفسه بالبروكسي: TCP إلى عنوانه ومنفذه، أو الحزم المعلَّمة من tailscaled ([جدار حماية النفق][cp-tunnel-fw]). ومنذ الإصدار v3.2.1، تحصل النسخة التي تملك `NET_ADMIN` أو `NET_RAW` أو `/dev/net/tun` على نطاق أسماء خاص بها على شبكة داخلية، لا مخرج لها إلا عبر بوابة. وتطبّق البوابة تلك القواعد في نطاق الأسماء الخاص بها، بعيدًا عن متناول النسخة ([الأنفاق المعزولة](proxies.md#copies-that-need-net_admin-or-net_raw)). لذلك يوقف البروكسي المتعطّل تطبيق الربح بدلًا من أن تتسرّب حركته ([طريقة العمل](proxies.md#how-it-works)). لا يمكن تشغيل خدمة عبر بروكسي عندما تحتاج إلى شبكة المضيف أو منافذ منشورة أو GPU أو جهاز من المضيف غير `/dev/net/tun` أو `SYS_ADMIN`، أو عندما تمنع شروطها البروكسيات أو الحاويات. ولا يمكن للنسخة أيضًا أن تتشارك مجلدًا من المضيف مع الأصل. ومنذ الإصدار v3.2.1، تعمل `NET_ADMIN` و`NET_RAW` و`/dev/net/tun` بعد أن يحدّد المالك خانة كلٍّ منها؛ وقبل ذلك كان كلٌّ منها مرفوضًا. والخدمة التي يمكن لشروطها أن تعلّق الحساب (Honeygain) كانت تعمل من قبل، وتحتاج الآن إلى تحديد خانة أيضًا. لذلك منذ الإصدار v3.2.1 يربح <!-- n:noproxy -->15<!-- /n --> من تطبيقات الربح الـ <!-- n:docker -->31<!-- /n --> من عنوان IP الخاص بالخادم فقط ([ما لا يمكن تشغيله](proxies.md#what-cannot-run-through-a-proxy)).
- **الأرباح.** يحتاج بعض المُجمِّعات إلى ملف تعريف ارتباط أو رمز منسوخ من متصفحك، وتنتهي صلاحية بعض هذه. ويذكر دليل كل خدمة أيّها.
- **بيانات الاعتماد في حالة السكون.** افتراضيًا، تحتفظ الواجهة بملف مفتاح التشفير في وحدة تخزين البيانات نفسها التي تضم قاعدة البيانات ([الكود][cp-fernet]). ومنذ الإصدار v3.1.0، ينقل `CASHPILOT_ENCRYPTION_KEY_FILE` المفتاح خارجها، إلى سر Docker (Docker secret) أو مدير أسرار مثلًا. وعندئذٍ ترفض الواجهة البدء بمفتاح لا يفك تشفير أيٍّ من بيانات الاعتماد المخزّنة ([الدليل](encryption-key.md)). تصل بيانات اعتماد تطبيقات الربح إلى كل عامل بوصفها متغيرات بيئة للحاوية، لذلك تكون افتراضيًا نصًا عاديًا في إعدادات Docker لذلك العامل (`docker inspect`). ومنذ الإصدار v3.1.0، مع `CASHPILOT_EARNER_SECRETS=file`، يُبقي العامل كلمات مرور معظم تطبيقات الربح في الكتالوج خارج تلك الإعدادات ([الدليل](earner-secrets.md)).
- **إعدادات حاويات تطبيقات الربح.** يُسقط العامل كل الصلاحيات (capabilities)، ثم يعيد ما يدرجه الكتالوج للخدمة. ويضبط `no-new-privileges` وحدًا لعدد العمليات (pids)، ويرفض الحاويات المميّزة (privileged) ([الكود][cp-hardening]، [الكود][cp-privileged]، [الإعدادات الأمنية الافتراضية](security-defaults.md)). يعمل Mysterium في نطاق أسماء الشبكة الخاص به على الجسر المحاط بالحاجز مع `NET_ADMIN` و`SETUID` و`SETGID`، على صورة حاوية مثبّتة ببصمة ([الكتالوج][cp-myst]). ويمكن لبيئة تشغيل gVisor الاختيارية أن تضيف نواة في مساحة المستخدم ([بيئات التشغيل](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **مقبس Docker.** منذ الإصدار v1.71.0 لا يملك العامل أي مقبس. فوكيل المقبس هو الذي يحمله: `drumsergio/cashpilot-socket-proxy` مع سياسة sockguard المضمّنة في صورة الحاوية ([compose][cp-sock]). وفلترته هي وسيلة الحماية. أما تركيبه بـ `:ro` فليس كذلك، لأن الربط للقراءة فقط لمقبس Unix لا يزال يسمح بكامل Docker API. يحصل العامل على نسخة مفلترة ترفض الحاويات المميّزة، وربط `/` أو المقبس، والصلاحيات أو الأجهزة الخارجة عمّا في الكتالوج ([وكيل المقبس](security-defaults.md#docker-socket-proxy)). ولا يحصل تطبيق الربح على المقبس أبدًا ([الكود][cp-mounts]). ومنذ sockguard 2.4.10 لا يربط الوكيل مسار المضيف المدرَج إلا بوصفه هو نفسه، لذلك لا يقود الرابط الرمزي المزروع في مجلد مسموح به إلى أي مكان، ومنذ الإصدار v4.0.2 يرفض `cashpilot-socket-proxy` عند بدء التشغيل المسارات المتداخلة في `CASHPILOT_PROXY_BIND_MOUNTS` و`CASHPILOT_COMPOSE_DIR` ([التفاصيل](security-defaults.md#docker-socket-proxy)). وما زالت قائمتا TrueNAS وCosmos، وعامل Unraid المثبَّت قبل قالب الوكيل، تركّب المقبس الخام في العامل ([متاجر التطبيقات](app-stores.md)).
- **العزل عن الشبكة المحلية.** مفعّل افتراضيًا منذ الإصدار v1.70.0، للتثبيتات الجديدة وللتثبيتات المرقّاة التي لا يوجد فيها تطبيق ربح على الجسر الافتراضي لـ Docker. يضع العامل تطبيقات الربح على جسره الخاص ويكتب له جدول جدار حماية ([الكود][cp-fence]). يُسقط الجدول النطاقات الخاصة، ونطاق tailnet، والبيانات الوصفية السحابية، والشبكات الفرعية المتصلة بالمضيف، والمضيف نفسه. ومع تفعيل اكتشاف عنوان IP العام، يُسقط أيضًا عنوان IP العام للمنزل ([العزل](isolation.md#lan-isolation-by-default)). أما التثبيت المرقّى الذي تقع تطبيقات الربح فيه على الجسر الافتراضي بالفعل فيبقى هناك إلى أن تضغط **Turn on isolation** (تشغيل العزل). ويعطّله `CASHPILOT_ISOLATION=off`. ومع ضبط `CASHPILOT_CONTAINER_NETWORK`، لا يكتب CashPilotClub أي حاجز لتلك الشبكة، وتكون قواعد جدار الحماية مسؤوليتك. وعلى Podman لا يوجد حاجز، وتذكر صفحة الأسطول ذلك ([الأوضاع](isolation.md#modes)، [الكود][cp-fence-mode]). ومنذ الإصدار 2.0.7 يُحاط Mysterium بالحاجز أيضًا. أما العقدة المنشورة حتى الإصدار 2.0.6 فتبقى على شبكة المضيف إلى أن تعيد نشرها ([Mysterium خلف الحاجز](mysterium-fence.md)). ويعرض فحصٌ ما تستطيع تطبيقات الربح الوصول إليه ([الفحص](isolation-check.md)).
- **الاتصالات الصادرة.** بخلاف التطبيقات نفسها، يتصل CashPilotClub بما يلي:
    - إصدارات GitHub، مرة يوميًا، لفحص التحديثات (يوقفه `CASHPILOT_UPDATE_CHECK=off`، [الكود][cp-update]).
    - `api.ipify.org` أو `ifconfig.me` أو `icanhazip.com` مرة كل ساعة من كل عامل، لمعرفة عنوان IP العام الخاص به (يوقفه `CASHPILOT_EGRESS_DETECT=off`، [الكود][cp-egress]).
    - CoinGecko وFrankfurter، لأسعار الصرف ([الكود][cp-rates]).
    - mempool.space وapi.kaspa.org وعُقد RPC العامة لـ Ethereum وEthereum Classic وPolygon وSolana، من أجل [الأرصدة على السلسلة](onchain.md).
    - iptoasn.com، لجدول أسماء الشبكات الخاص بـ CashPilotClub، مرة في الأسبوع على الأكثر، ما دام [النشاط](activity.md#network-names-and-countries) مفعّلًا على أحد العمّال أو كانت فحوص IP غير معطّلة ([الكود][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com) وcheck.torproject.org وspamhaus.org، لقوائم [جودة IP](ip-quality.md)، مرة يوميًا على الأكثر (قائمة Tor كل 6 ساعات). ولا يُرسَل أي عنوان IP خارجي. ويوقفها Settings → IP checks → Off (الإعدادات، فحوص IP، إيقاف).
    - proxycheck.io وapi.ipapi.is وapi.abuseipdb.com، فقط عندما يضبط المالك فحوص IP على الوضع المتصل بالإنترنت (online). ويتلقى كل منها عنوان IP الخارجي الذي يفحصه ([جودة IP](ip-quality.md#the-online-services)).
    - كل مزوّد، من أجل المُجمِّعات.

    وتقدّم لوحة التحكم خطوطها وChart.js بنفسها، لذلك لا يتصل عرض الصفحة بأي شبكة CDN.

لا يرسل أي من المشاريع بيانات قياس عن بُعد (telemetry) للاستخدام في الكود الذي قرأناه. ولم يكن ممكنًا قراءة الملف التنفيذي المغلق لـ IGM.

كل مشروع هنا يمرّر بيانات اعتماد التطبيقات إلى الحاويات بوصفها متغيرات بيئة، ويمرّر InternetIncome بعضها بوصفها وسائط أوامر أيضًا، لذلك تكون على المضيف الذي يشغّل التطبيقات نصًا عاديًا في إعدادات الحاوية لدى Docker (`Env` و`Args` في `docker inspect`)، يستطيع قراءتها أي شخص لديه وصول إلى Docker. ومنذ الإصدار v3.1.0 يستطيع CashPilotClub اختياريًا إبقاء كلمات مرور معظم تطبيقات الربح في الكتالوج خارجها (راجع ملاحظات CashPilotClub). ولا يصف صف "بيانات الاعتماد في حالة السكون" إلا النسخة المخزّنة.

## كيف أحصينا { #how-we-counted }

- **CashPilotClub.** الخدمات الموجودة في الكتالوج بالحالة active أو beta ولها صورة حاوية Docker، دون احتساب حوسبة GPU أو مجمّعات التعدين. يأتي الرقم في هذه الصفحة من `cashpilot-tools-catalog generate-readme-tables`، ويفشل CI إذا انحرف.
- **money4band 5.0.0.** ملف JSON واحد لكل تطبيق في `config/catalog/supported/`: 15. أما "35 تطبيقًا" في README فتحتسب أيضًا كتالوج المجتمع، المعطّل افتراضيًا ([الإعدادات][m4b-community])، والتطبيقات التي لا صورة Docker لها، والتطبيقات المُسقطة.
- **IGM.** الإدخالات في `apps.json`: 20، كلها مفعّلة. ولا تُحتسب حاوية البروكسي وWatchtower والحاويات الجانبية للمطالبة.
- **InternetIncome.** كل كتلة تعليق `# Starting ... container` في `internetIncome.sh`، بخلاف كتلتي البروكسي وWatchtower: 26. كتلتا Chrome وFirefox الخاصتان بـ Ebesucher تطبيق واحد، وكذلك EarnFM وEarnFM Fleetshare، اللذان يستخدمان حساب EarnFM نفسه. وتشغّل كتلة إضافات Depin كلًّا من Grass وGradient ([السكربت][ii-depin])، أي تطبيقين. المجموع 25. ويسرد جدول README ثلاثين تطبيقًا، بعضها برابط تسجيل فقط.
- **CashFactory.** خدمات الكسب في `docker-compose.yml`: 11. ولا تُحتسب Portainer وخادم الويب وحاويتا Watchtower. وهناك خدمة واحدة معلَّقة بتعليق.
- **إضافات HA.** مجلدات الإضافات التي فيها ملف إعدادات: 10. تستخدم تسع منها `config.yaml` وتستخدم EarnFM الملف `config.yml` ([EarnFM][ha-earnfm]).
- **المزوّدون المتوقفون.** يُحتسب المزوّد متوقفًا عندما تدرجه صفحة [الخدمات المتوقفة](discontinued-services.md) لدينا على أنه متوقف. ويُحتسب Pawns أيضًا: فصفحته نفسها تقول إنه لم يعد يقدّم مشاركة عرض النطاق ([Pawns][pawns-end]). وفحصنا كل قائمة في 2026-12-09.

لم نتحقق مما إذا كان كل تطبيق في كل قائمة لا يزال يدفع.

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
