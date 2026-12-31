---
source_hash: 0aca8b8904ef
---
# متاجر التطبيقات { #app-stores }

يمكنك تثبيت CashPilotClub من متجر التطبيقات في عدة أنظمة للخوادم المنزلية.
تثبّت الحزم التي تحتوي على عامل محلي لوحة التحكم (`drumsergio/cashpilot`) والعامل
(`drumsergio/cashpilot-worker`) الذي يشغّل حاويات الخدمات ويوقفها.
تثبّت قوالب Unraid وتطبيق Umbrel وحزمتا CasaOS وRuntipi أيضًا
وكيل مقبس Docker من `docker-compose.yml`، لذلك لا يحمل العامل فيها
مقبس Docker الخام أبدًا. أما تطبيق TrueNAS وإدراج Cosmos والحزمة الموجودة
في طلب السحب المفتوح لمتجر تطبيقات CasaOS فلا تزال تركّب مقبس Docker
في العامل مباشرةً.

أيًّا كان المتجر الذي تستخدمه، أبقِ لوحة التحكم على شبكتك المحلية (LAN) أو شبكة VPN. فهي تستطيع إصدار أوامر
إلى العامل، والعامل يتحكم في Docker على المضيف. وحيث يحمل العامل
المقبس بنفسه، يعني ذلك صلاحيات root على المضيف.

## المُدرَجة حاليًا { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

يحتاج Unraid إلى ترخيص. إن لم يكن لديك ترخيص بعد، يمكنك شراؤه عبر [رابط الإحالة](https://unraid.net/pricing?via=b4de8c) الخاص بنا. رابط إحالة: قد تحصل CashPilotClub على عمولة دون أي تكلفة إضافية عليك.

ابحث عن **CashPilot** في تبويب Apps وثبّت ثلاثة قوالب:
`cashpilot` (لوحة التحكم) و`cashpilot-socket-proxy` و`cashpilot-worker`.

1. ثبّت `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). هي الحاوية الوحيدة التي تركّب `/var/run/docker.sock`، للقراءة فقط، وليس لها شبكة، وتأتي سياسة sockguard وبصمتها مدمجتين في صورة الحاوية.
2. ثبّت `cashpilot` ثم `cashpilot-worker`. اضبط نفس `CASHPILOT_API_KEY` على الاثنين. يتشارك العامل والوكيل مجلد المضيف `/var/run/cashpilot-docker`، حيث يقدّم الوكيل المقبس المُرشَّح ويكتب `policy.digest`.

في التثبيت الجديد، يضع العامل افتراضيًا حاجزًا يفصل تطبيقات الربح التابعة له عن شبكتك المحلية (**LAN isolation** هو
`auto`). اضبط **Settings**، **Docker**، **Preserve user defined networks** على
**Yes**، وإلا فستبقى تطبيقات الربح متوقفة بعد كل إعادة تشغيل إلى أن يعيدها
العامل.

يُبقي التثبيت الذي يسبق الوكيل عامله على المقبس الخام، لأن
Community Applications لا تغيّر أبدًا حاوية مثبّتة. لنقله:

1. أوقف `cashpilot-worker`.
2. ضع وسومًا على ما أنشأه العامل القديم، كي يظل العامل قادرًا على إدارته من خلف
   الوكيل. يعمل هذا مرة واحدة بالمقبس الخام ثم يخرج:

   يستخدم هذا المثال عامل الإصدار 3.x لإجراء الترحيل قبل الترقية.
   يشغّل عامل الإصدار 4.0 هذا الترحيل أيضًا. ويستدعي أمره `python -m app.owner_migrate`
   الأمر `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   يحتفظ بنسخة من كل وحدة تخزين (volume) ينقلها باسم `<volume>-pre-isolation`.
   تحقّق من نجاحه: يجب أن يطبع `echo $?` بعده مباشرةً `0`. إذا
   طبع أي شيء آخر، فاقرأ مخرجات الأمر، وأصلح السبب، وشغّل
   الأمر نفسه مرة أخرى. تُسجَّل كل خطوة في المجلد `cashpilot-migrate`،
   لذلك يُكمل التشغيل التالي ما بدأه التشغيل الفاشل. لا تثبّت
   الوكيل إلى أن يخرج الأمر بالرمز `0`.

   ثم اقرأ السطر الأخير من مخرجاته. تعني *Migration complete* أن
   العامل يستطيع إدارة كل شيء من خلف الوكيل. وتعني *Migration done, with N
   thing(s) left as they were* أن الأمر وجد شيئًا لم يستطع
   نقله، مثل وحدة تخزين أو شبكة تستخدمها أيضًا حاوية لم ينشرها
   العامل. تسمّي الأسطر التي فوقه كلًّا منها والأمر الذي
   يحرّره. شغّل تلك الأوامر ثم الترحيل مرة أخرى، إلى أن يقول السطر الأخير
   *Migration complete*. أي شيء تتركه على حاله يظل يعمل، لكن
   العامل لا يستطيع إدارته من خلف الوكيل.
3. ثبّت `cashpilot-socket-proxy` كما في الأعلى.
4. عدّل `cashpilot-worker`: احذف المسار **Docker Socket**، وأضف من القالب الحالي المسار **Filtered socket** و`DOCKER_HOST` والمعامل الإضافي `--label cashpilot.deployed-by=worker`. أو احذف الحاوية وثبّت القالب من جديد بنفس المجلد **Data**. اضبط **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) على نفس الإصدار `X.Y.Z` الذي يستخدمه الوكيل. اضبط **Repository** للوحة التحكم على `drumsergio/cashpilot:X.Y.Z`.

القوالب في https://github.com/GeiserX/CashPilot/tree/main/unraid تثبّت لوحة التحكم ووكيل المقبس والعامل على إصدار محدد. تحتفظ الحاويات المثبتة بوسوم صورها المحفوظة. للترقية:

1. أنشئ نسخة احتياطية أولًا. اتبع [إنشاء نسخة احتياطية قبل تغيير أي شيء](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). النسخة الاحتياطية التلقائية موجودة على نفس القرص الذي توجد عليه البيانات، لذلك لا تغني عن هذه النسخة. على Unraid تُسمّى حاوية لوحة التحكم `cashpilot`: حيثما يرد `cashpilot-ui` في أحد أوامر النسخ الاحتياطي، اكتب `cashpilot`. وحيثما تستخدم خطوة ما `docker compose stop`، أوقف الحاويات من صفحة **Docker** بدلًا من ذلك.
2. أوقف `cashpilot-worker`.
3. اضبط **Repository** للوحة التحكم (`drumsergio/cashpilot:X.Y.Z`) على الإصدار المطلوب وانقر **Apply**.
4. عدّل `cashpilot-socket-proxy`، واضبط **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) على الإصدار المطلوب، ثم انقر **Apply**. (إذا كنت تترقّى من 3.x، فأفرغ أيضًا **Post Arguments** `serve --config /config/sockguard.yaml` واحذف المسار `/config` **Policy** غير المستخدم؛ راجع `UPGRADING.md`.)
5. عدّل `cashpilot-worker`، واضبط **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) على نفس الإصدار، ثم انقر **Apply**.
6. إذا كان لديك عمّال على أجهزة أخرى، فقد أوقفهم النسخ الاحتياطي أيضًا. حدّثهم وشغّلهم من جديد: [ترقية كل عامل ووكيل المقبس الخاص به](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

يوجد CashPilotClub في قناة **community** الخاصة بـ TrueNAS. افتح Apps، ثم Discover Apps،
وابحث عن **CashPilot**.

يُحافَظ على تعريف التطبيق في
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) وهو يثبّت
بصمة (digest) دقيقة لصورة الحاوية. تنقله روبوتات TrueNAS نفسها إلى الإصدارات الجديدة، لذلك قد يكون
متأخرًا ببضعة إصدارات عن أحدث إصدار من CashPilotClub.

يركّب عامله اليوم مقبس Docker مباشرةً، دون وكيل مقبس. وقد
رفض كتالوج TrueNAS إضافة وكيل لهذا التطبيق وحده
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): فهو يريد تصميمًا واحدًا لوكيل المقبس
لكل تطبيق في الكتالوج يستخدم مقبس Docker. إلى أن يتوفر ذلك،
ثبّت باستخدام Docker Compose إذا كنت تريد الوكيل
([البدء](getting-started.md)).

### Cosmos { #cosmos }

يوجد CashPilotClub في سوق Cosmos ServApps باسم **CashPilot**.
يوجد الإدراج في مستودع السوق نفسه، على
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot)،
وهو متأخر اليوم عن طرق التثبيت الأخرى لدينا:

- يشغّل `drumsergio/cashpilot:latest` و`drumsergio/cashpilot-worker:latest`،
  لذلك يحصل التثبيت على أي بناء يشير إليه هذان الوسمان في ذلك الوقت.
- يركّب `/var/run/docker.sock` في العامل مباشرةً، دون وكيل
  مقبس. وهناك يملك العامل صلاحيات root على المضيف.

يوجد طلب سحب يضيف وكيل المقبس ويثبّت وسوم صور الحاويات على إصدار محدد، وهو بانتظار
المراجعة ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
إلى أن يُدمج، ثبّت باستخدام Docker Compose
بدلًا من ذلك ([البدء](getting-started.md)).

### Umbrel { #umbrel }

أضف متجر تطبيقات المجتمع الخاص بـ GeiserX في umbrelOS: افتح App Store، وانقر
القائمة **⋯**، واختر **Community App Stores**، والصق
https://github.com/GeiserX/umbrel-app-store

ثم ثبّت CashPilotClub من ذلك المتجر. يثبّت التطبيق لوحة التحكم ووكيل مقبس
Docker وعاملًا باسم `umbrel`، لذلك يمكنك نشر تطبيقات الربح على
جهاز Umbrel نفسه. الوكيل وحده يركّب مقبس Docker الخاص بـ umbrelOS، للقراءة فقط،
ويفصل الحاجز تطبيقات الربح عن شبكتك المحلية وعن جهاز Umbrel. يحدّث Umbrel
العامل مع التطبيق معًا. ويمكن للعمال على آلات أخرى الانضمام من
صفحة الأسطول.

عند فتحه لأول مرة، استخدم كلمة المرور التي يعرضها Umbrel كرمز إعداد
CashPilotClub. ثم اختر كلمة مرور خاصة بحساب مالك CashPilotClub.

قبل إلغاء تثبيت التطبيق، أزل كل تطبيق ربح من لوحة التحكم.
يلغي umbrelOS تثبيت التطبيق دون خطوة يمكنها إزالة تطبيقات الربح، لذلك
ستظل تعمل دون العامل الذي يُبقي حاجزها قائمًا.
تزيل [إزالة CashPilotClub بالكامل](uninstall.md#umbrel) أي تطبيقات متبقية.

## بانتظار المراجعة { #waiting-for-review }

### CasaOS { #casaos }

طلب سحب إلى متجر تطبيقات CasaOS مفتوح حاليًا:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

إلى أن يُدمج، ثبّته كتطبيق مخصّص: في CasaOS اختر App Store،
ثم Custom Install، ثم Import، والصق محتويات
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

استخدم CasaOS 0.4.5 أو أحدث.

يثبّت الملف لوحة التحكم ووكيل المقبس والعامل على الإصدار الدقيق
نفسه. أبقِ الوسوم الثلاثة متطابقة. تتضمن صورة حاوية الوكيل السياسة
الخاصة بذلك العامل.

## جاهزة، ولم تُقدَّم بعد { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

الحزمة جاهزة في
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
لكنها ليست بعد في متجر تطبيقات Runtipi. لاستخدامها الآن، أضف متجر تطبيقات
GeiserX في Runtipi، ضمن **Settings**، **App stores**:
https://github.com/GeiserX/runtipi-appstore

يثبّت تطبيق CashPilotClub فيه وكيل المقبس نفسه. ويحتفظ بأسماء الخدمات
ومجلدات البيانات من إصداراته الأقدم، لذلك يستبدلها التحديث في مكانها.

## أنظمة أخرى { #other-systems }

لأي نظام آخر، استخدم `docker-compose.yml` من المستودع، كما في
[البدء](getting-started.md).
