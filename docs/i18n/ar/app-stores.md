---
source_hash: 07950ab5fb39
---
# متاجر التطبيقات { #app-stores }

يمكنك تثبيت CashPilot من متجر التطبيقات في عدة أنظمة للخوادم المنزلية.
تثبّت الحزم التي تحتوي على عامل محلي لوحة التحكم (`drumsergio/cashpilot`) والعامل
(`drumsergio/cashpilot-worker`) الذي يشغّل حاويات الخدمات ويوقفها.
تثبّت قوالب Unraid وحزمتا CasaOS وRuntipi أيضًا
وكيل مقبس Docker من `docker-compose.yml`، لذلك لا يحمل العامل فيها
مقبس Docker الخام أبدًا. أما تطبيق TrueNAS والحزمة الموجودة
في طلب السحب المفتوح لمتجر تطبيقات CasaOS فلا تزال تركّب مقبس Docker
في العامل مباشرةً.

أيًّا كان المتجر الذي تستخدمه، أبقِ لوحة التحكم على شبكتك المحلية (LAN) أو شبكة VPN. فهي تستطيع إصدار أوامر
إلى العامل، والعامل يتحكم في Docker على المضيف. وحيث يحمل العامل
المقبس بنفسه، يعني ذلك صلاحيات root على المضيف.

## المُدرَجة حاليًا { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

يحتاج Unraid إلى ترخيص. إن لم يكن لديك ترخيص بعد، يمكنك شراؤه عبر [رابط الإحالة](https://unraid.net/pricing?via=b4de8c) الخاص بنا. رابط إحالة: تحصل CashPilotClub على 10% من سعر الترخيص، دون أي تكلفة إضافية عليك.

ابحث عن **CashPilot** في تبويب Apps وثبّت ثلاثة قوالب:
`cashpilot` (لوحة التحكم) و`cashpilot-socket-proxy` و`cashpilot-worker`.

أبقِ مجلد **Policy** الخاص بالوكيل على قيمته الافتراضية،
`/mnt/user/appdata/cashpilot-socket-proxy`. تستخدم الأوامر أدناه والنظرة العامة
للقالب وخطوات تحديث العامل كلها ذلك المجلد. وفي مجلد آخر
لا يجد الوكيل أي سياسة ولا يقدّم أي مقبس.

1. اكتب سياسة الوكيل من طرفية Unraid. الأمر موجود في النظرة العامة لقالب
   `cashpilot-socket-proxy`. وهو يكتب
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` من صورة حاوية
   العامل ويطبع بصمة السياسة. إذا فشل الأمر،
   فتوقف هنا. بعد أن ينجح، انقل الملف إلى مكانه.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. ثبّت `cashpilot-socket-proxy`. إنها الحاوية الوحيدة التي تركّب
   `/var/run/docker.sock`، للقراءة فقط، وليس لها أي شبكة.
3. ثبّت `cashpilot`، ثم `cashpilot-worker`. اضبط القيمة نفسها لـ
   `CASHPILOT_API_KEY` على كليهما، وضع البصمة في الحقل
   **Proxy policy fingerprint** الخاص بالعامل. يتشارك العامل والوكيل مجلد المضيف
   `/var/run/cashpilot-docker`، حيث يقدّم الوكيل المقبس
   المُرشَّح.

يضع العامل افتراضيًا حاجزًا يفصل تطبيقات الربح التابعة له عن شبكتك المحلية (**LAN isolation** هو
`auto`). اضبط **Settings**، **Docker**، **Preserve user defined networks** على
**Yes**، وإلا فستبقى تطبيقات الربح متوقفة بعد كل إعادة تشغيل إلى أن يعيدها
العامل.

يُبقي التثبيت الذي يسبق الوكيل عامله على المقبس الخام، لأن
Community Applications لا تغيّر أبدًا حاوية مثبّتة. لنقله:

1. أوقف `cashpilot-worker`.
2. ضع وسومًا على ما أنشأه العامل القديم، كي يظل العامل قادرًا على إدارته من خلف
   الوكيل. يعمل هذا مرة واحدة بالمقبس الخام ثم يخرج:

   استبدل `X.Y.Z` بالإصدار الظاهر في قالب العامل الحالي.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. عدّل `cashpilot-worker`: أزل المسار **Docker Socket**، وأضف
   المسار **Filtered socket** و`DOCKER_HOST` والبصمة والمعامل الإضافي
   `--label cashpilot.deployed-by=worker` من القالب
   الحالي. أو أزل الحاوية وثبّت القالب مرة أخرى بالمجلد
   **Data** نفسه.
   اضبط **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) على إصدار `X.Y.Z` نفسه المستخدم للسياسة.
   اضبط **Repository** للوحة التحكم على `drumsergio/cashpilot:X.Y.Z`.

تثبّت القوالب في https://github.com/GeiserX/CashPilot/tree/main/unraid لوحة التحكم والعامل على إصدار محدد. تحتفظ الحاويات المثبّتة بوسوم صورها. للترقية، أوقف العامل أولًا وخذ أمر السياسة لإصداره المستهدف من قالب الوكيل الحالي.

1. شغّل أمر السياسة مرة أخرى. فهو يزيل أي ملف مرشّح من تشغيل سابق
   قبل أن يكتب ملفًا جديدًا. إذا فشل الأمر، فتوقف هنا.
2. قارن الملفين واقرأ ما يتغيّر:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. بعد مراجعة الفروق (diff)، شغّل هذا الأمر بشكل منفصل لنقل الملف الجديد
   إلى مكانه.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   بعد تفعيل السياسة، أعد تشغيل `cashpilot-socket-proxy`. عدّل العامل مرة واحدة لضبط **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) على الإصدار المستهدف و**Proxy policy fingerprint** على البصمة الجديدة. اضبط **Repository** (`drumsergio/cashpilot:X.Y.Z`) للوحة التحكم على الإصدار نفسه.

### TrueNAS SCALE { #truenas-scale }

يوجد CashPilot في قناة **community** الخاصة بـ TrueNAS. افتح Apps، ثم Discover Apps،
وابحث عن **CashPilot**.

يُحافَظ على تعريف التطبيق في
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot وهو يثبّت
بصمة (digest) دقيقة لصورة الحاوية. تنقله روبوتات TrueNAS نفسها إلى الإصدارات الجديدة، لذلك قد يكون
متأخرًا ببضعة إصدارات عن أحدث إصدار من CashPilot.

### Umbrel { #umbrel }

أضف متجر التطبيقات المجتمعي GeiserX في umbrelOS: افتح App Store، وانقر على القائمة
**⋯**، واختر **Community App Stores**، والصق
https://github.com/GeiserX/umbrel-app-store

ثم ثبّت CashPilot من ذلك المتجر. فهو يثبّت لوحة التحكم فقط،
عبر بوابة تطبيقات Umbrel. عند فتحها لأول مرة، استخدم كلمة المرور التي
يعرضها Umbrel كرمز إعداد CashPilot. ثم اختر كلمة مرور خاصة بك لحساب مالك
CashPilot. لتشغيل تطبيقات الربح، اربط عاملًا على آلة Linux منفصلة
أو آلة افتراضية من صفحة الأسطول.

## بانتظار المراجعة { #waiting-for-review }

### CasaOS { #casaos }

طلب سحب إلى متجر تطبيقات CasaOS مفتوح حاليًا:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

إلى أن يُدمج، ثبّته كتطبيق مخصّص: في CasaOS اختر App Store،
ثم Custom Install، ثم Import، والصق محتويات
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

يحتاج إلى CasaOS 0.4.5 أو أحدث: فابتداءً من ذلك الإصدار يُبنى مدير التطبيقات فيه على
Docker Compose 2.23، الذي يقرأ سياسة وكيل المقبس من الملف.
أما الإصدارات الأقدم فتُسقطها، وعندها لا يستطيع العامل الوصول إلى Docker.

يثبّت ذلك الملف إصدارًا دقيقًا. قبل أن تستورده، اضبط وسمَي صورتي الحاوية كليهما
(`drumsergio/cashpilot` و`drumsergio/cashpilot-worker`) على أحدث
إصدار من https://github.com/GeiserX/CashPilot/releases. تتبع سياسة الوكيل
في الملف الفرع `main`؛ إذا قالت صفحة حالة العامل إن سياسته
قديمة، فاستورد الملف مرة أخرى.

## جاهزة، ولم تُقدَّم بعد { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

الحزمة جاهزة في
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
لكنها ليست بعد في متجر تطبيقات Runtipi. لاستخدامها الآن، أضف متجر تطبيقات
GeiserX في Runtipi، ضمن **Settings**، **App stores**:
https://github.com/GeiserX/runtipi-appstore

يثبّت تطبيق CashPilot فيه وكيل المقبس نفسه. ويحتفظ بأسماء الخدمات
ومجلدات البيانات من إصداراته الأقدم، لذلك يستبدلها التحديث في مكانها.

## أنظمة أخرى { #other-systems }

لأي نظام آخر، استخدم `docker-compose.yml` من المستودع، كما في
[البدء](getting-started.md).
