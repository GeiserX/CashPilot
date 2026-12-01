---
source_hash: 8dce62a2140c
---
# Vergi için gelir dışa aktarımı { #income-export-for-taxes }

**Payouts** (Ödemeler) sayfasını açın, **Income for taxes** (Vergi için gelir) bölümünü bulun ve bir tarih aralığı, bir para birimi ve bir biçim seçin. **This year** (Bu yıl) bugüne kadar uzanır, **Last year** (Geçen yıl) ise önceki takvim yılını kapsar. Mevcut geçmişi bugüne kadar dışa aktarmak için tarihleri boş bırakın. CashPilot UTC tarihleri kullanır ve aralığın iki ucunu da dahil eder.

**Format** (Biçim) üç seçenek sunar:

- **CashPilot CSV (all rows).** (tüm satırlar) Aşağıdaki sütunlarla, tüm kazanılmış, tahakkuk etmiş ve ödeme satırları.
- **Koinly universal: payouts (cash basis).** (ödemeler, nakit esası) Koinly'nin olduğu gibi içe aktardığı bir dosya. Onaylanmış her ödeme için bir satır içerir. Bkz. [Koinly dosyası](#koinly-file).
- **Koinly universal: earnings (accrual basis).** (kazanç, tahakkuk esası) Aynı Koinly biçimi; kazanılmış ve tahakkuk etmiş gelir, tamamlanmış her UTC ayı için toplanır.

Bu dışa aktarım vergi tavsiyesi değildir. CashPilot'un gördüklerini kaydeder. Neyi ve ne zaman beyan etmeniz gerektiğine, beyanda bulunduğunuz yerin vergi kuralları karar verir.

CashPilot kazanç okumalarını kaydettikten 400 gün sonra siler. Bir sonraki artışı ölçebilmek için her hizmetin daha eski son okumasını saklar. CSV kalan geçmişi kullanır, bu yüzden geçmiş bir yıl, kazanılmış veya tahakkuk etmiş gelirinin yalnızca bir kısmını içerebilir.

## Yıllık hatırlatma { #the-yearly-reminder }

CashPilot, 1 Aralık ile 31 Ocak arasında sahiplerine dışa aktarma dosyasını indirmelerini hatırlatır. Hatırlatma, panodaki zil simgesinde dosyanın ve bu sayfanın bağlantılarıyla görünür. Bildirim kanallarınız hatırlatmayı aralıkta ve ocakta birer kez, **Ayarlar** > **Bildirimler** bölümünde belirlenen sessiz saatlerin dışında alır. Varsayılan sessiz saatler 21:00 ile 09:00 arasıdır. Hatırlatma yalnızca CashPilot'ta o yıl için sıfırdan büyük bir ölçüm veya onaylanmış bir ödeme varsa görünür.

- **Aralıkta** yılın kapanmak üzere olduğunu söyler. İspanya dahil çoğu ülke
  takvim yılını vergilendirir.
- **Ocakta** yıl tamamlanmıştır. Bu aynı zamanda yılın tamamının hâlâ burada
  olduğu son aydır: okumalar 400 gün sonra silinir, bu yüzden yılın ilk günleri
  şubat başında gitmeye başlar. Beyan genellikle daha sonra yapılır, örneğin
  İspanya'da nisan–haziran arasında; bu yüzden yılı ocakta indirin ve dosyayı
  saklayın.

Aralıkta **Dismiss** (Kapat), hatırlatmayı 1 Ocak'a kadar gizler; o tarihte tam
yıl için bir kez daha görünür. Ocakta **Dismiss** (Kapat), hatırlatmayı bir sonraki aralığa kadar gizler.

## Bir muhasebe esası seçin { #choose-an-accounting-basis }

- **Nakit esası.** Ödeme satırlarını kullanın. Bu satırlar hizmetin ödediği parayı kaydeder. CashPilot yalnızca onaylanmış ödemeleri dahil eder.
- **Tahakkuk esası.** Kazanılmış (earned) ve tahakkuk etmiş (accrued) satırları kullanın. Kazanılmış satırlar, hizmetin koşullarına göre çekebileceğiniz alacağı gösterir. Tahakkuk etmiş satırlar, havuzun hiçbir zaman ödemeyebileceği ödenmemiş havuz alacağını gösterir.

Aynı gelir için tek bir esas kullanın. Ödeme satırlarını kazanılmış ve tahakkuk etmiş satırlara eklemek aynı parayı iki kez sayabilir. Beyannamenize hangi esasın uygulandığını kontrol edin.

## CSV sütunları { #csv-columns }

| Sütun | Anlamı |
|---|---|
| date | Sonraki okumanın veya ödemenin UTC günü. Bir ödeme, girdiğiniz tarihi veya CashPilot'un onu algıladığı günü kullanır. |
| period_start | Bu hizmet ve kaynak için önceki okumanın UTC günü. Ödemelerde boştur. Okumalar arasındaki bir boşluk, tutarın aralığın tamamını kapsadığı anlamına gelir. |
| kind | earned (kazanılmış), accrued (tahakkuk etmiş) veya payout (ödeme). |
| service | CashPilot hizmet kimliği. |
| coin | CashPilot'un kaydettiği para birimi veya token kodu. |
| amount | O para birimi veya token cinsinden tutar. |
| usd_rate | Bir birim coin başına ABD doları sayısı. |
| usd_value | ABD doları cinsinden değerlenmiş tutar. |
| local_currency | Dışa aktarım için seçtiğiniz itibari para birimi. |
| local_rate | Bir ABD doları başına seçtiğiniz para biriminin birim sayısı. |
| local_value | Seçtiğiniz para birimi cinsinden değerlenmiş tutar. |
| method | Kaydedildiyse ödeme yöntemi. |

Boş bir değerleme, kurun mevcut olmadığı anlamına gelir. Yerel tutar yine de vardır. CashPilot, kazanç okumalarındaki Grass puanları gibi dahili puanları atlar. Kaynak başına ilk okuma bir açılış bakiyesi sağlar. Sonraki satırlar artışları kaydeder, bu yüzden CSV seçilen aralıktaki en eski okumadan sonra başlayabilir.

Aynı hesabı birden fazla kaynak okuyorsa CSV o geliri birden fazla kez sayabilir.

USD kuru, sonraki okumadan veya ödeme kaydından gelir. CashPilot bir okumanın fiyatını sonradan doldurduğunda, CoinGecko'nun o gün için 00:00 UTC'deki fiyatını kullanır. CashPilot, USD'yi seçtiğiniz para birimine dönüştürmek için satırın gününde veya ondan önceki en son ECB referans kurunu kullanır. Bu, hafta sonlarını, tatilleri ve ECB'nin kurunu henüz yayımlamadığı günleri kapsar. [Frankfurter günlük kurları](https://frankfurter.dev/v1/)

Frankfurter, dışa aktarım için şu para birimlerini listeler. [Desteklenen para birimleri](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR ve ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD ve ZAR.

Para biriminiz bu listenin dışındaysa veya Frankfurter kullanılamıyorsa USD'yi seçin.

## Koinly dosyası { #koinly-file }

İki Koinly biçimi de Koinly'nin Universal şablonunu kullanır. Koinly sütunları adlarına göre okur. [Koinly Universal şablonu](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Örnekteki tutarlar uydurmadır.

| Sütun | CashPilot'un yazdığı |
|---|---|
| Date | YYYY-MM-DD HH:mm:ss biçiminde UTC zamanı. Bir ödeme kaydedilen zamanını korur. Elle girdiğiniz bir ödeme 12:00:00 gösterir. Aylık bir kazanç satırı, ayının son gününü 00:00:00'da kullanır. |
| Sent Amount, Sent Currency | Boş. Gelir bir yatırmadır, bu yüzden yalnızca Received tarafı doldurulur. |
| Received Amount, Received Currency | Tutar ve CashPilot'un kaydettiği şekliyle coin. |
| Fee Amount, Fee Currency | Boş. CashPilot ücretleri kaydetmez. |
| Net Worth Amount, Net Worth Currency | Seçtiğiniz para birimindeki değer. O kur eksikse değer USD cinsindendir. Coin'in fiyatı yoksa ikisi de boştur ve Koinly bu durumda kendi fiyatını kullanır. Aylık bir satırın değeri yalnızca içindeki her okumanın aynı para biriminde bir değeri olduğunda vardır. |
| Tag | Madencilik hizmetleri için mining, DePIN hizmetleri için reward, bant genişliği, depolama ve işlem gücü hizmetleri için other income. Koinly üçünü de gelir olarak sayar. |
| Description | CashPilot, hizmet kimliği ve ödeme yöntemi ya da satırın kapsadığı ay (ilk gününden son gününe). |
| TxHash | Boş. CashPilot işlem hash'lerini kaydetmez. |

Koinly bir vergi raporunu, bir vergi yılındaki işlem sayısına göre fiyatlandırır: 100, 1.000, 3.000 veya 10.000'e kadar. [Koinly vergi planları](https://support.koinly.io/en/articles/9856841-tax-plans) Kazanç okumaları her hizmet için yaklaşık günde bir kez gelir, bu yüzden okuma başına bir satır, 10 hizmeti yılda yaklaşık 3.650 satıra çıkarır. Bu nedenle tahakkuk dosyasında her ay, hizmet, coin ve tür için bir satır bulunur: 10 hizmet için yılda yaklaşık 120 satır. CashPilot her okumayı aya eklemeden önce ona kendi gününün değerini verir. Bu yüzden her okumanın bir değeri olduğunda, ayın toplam değeri CashPilot CSV'dekiyle aynıdır. Bedeli tarihtir: Koinly coin'lerin ayın son gününde geldiğini görür. Her alımı kendi gününde beyan etmeniz gerekiyorsa CashPilot CSV'yi kullanın.

Tahakkuk dosyası yalnızca tam ve tamamlanmış UTC aylarını içerir, bu yüzden bir ay satırı içe aktardıktan sonra normalde değişmez:

- Aralık ay sınırlarına oturtulur. Başlangıç, ayının 1'ine geri çekilir; bitiş ise ayının son gününe ileri alınır.
- İçinde bulunulan ay, bugünün okuması hâlâ değiştiği için bitene kadar dışarıda bırakılır. Eklemek için ay bittikten sonra yeniden dışa aktarın.
- 400 günlük silme işleminin okumalarından birini kaldırabileceği bir ay da dışarıda bırakılır. **Income for taxes** (Vergi için gelir), siz indirmeden önce dosyanın hangi ayları içerdiğini gösterir.
- Sonraki bir dışa aktarım her satırın tarihini, coin'ini ve tutarını tekrarlar, bu yüzden Koinly onu yinelenen kayıt olarak atlar. [Koinly yinelenen kayıt algılama](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Boş bir Net Worth, CashPilot eksik bir fiyatı doldurduğunda daha sonra bir değer alabilir. Koinly ilk içe aktardığınız satırı saklar.
- Tamamlanmış bir ay yine de değişebilir. CashPilot Desktop'ı eşleştirdiğinizde daha önceki okumaları gönderir ve CashPilot eksik bir fiyatı daha sonra doldurabilir. Bir istemciyi eşleştirdikten sonra veya bir ayın toplamı Koinly'dekinden farklı olduğunda, önce yeni dışa aktarımı indirin ve o ayı hâlâ içerdiğini doğrulayın (saklama süresini aşmış eski aylar dışarıda bırakılır). Ardından yeni dosyayı içe aktarmadan önce o ayın CashPilot satırlarını Koinly'de kalıcı olarak silin. Normal bir silme, satırın yalnızca üstünü çizer. Koinly bu durumda yeni dosyadaki aynı satırı yinelenen kayıt olarak atlar ve o gelir eksik kalır. [Koinly: işlemleri silme ve kalıcı olarak silme](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Aralık hiç tamamlanmış ay içermiyorsa CashPilot dışa aktarımı reddeder ve nedenini söyler.

Nakit dosyasında onaylanmış her ödeme için bir satır bulunur. Ödemeler genellikle okumalardan çok daha azdır, bu yüzden nakit esası işlem sayısını en düşük tutar. Beyanınız izin veriyorsa bunu kullanın.

Daha önce içe aktardığınız bir ödemeyi yeniden oluşturduysanız ve Koinly'deki satırı kalıcı olarak sildiyseniz ödemeyi yeni dışa aktarma dosyasından yeniden içe aktarın. Özgün satır duruyorsa Description ve Tag dahil iki satırın tamamını karşılaştırın. Satırlar eşleşiyorsa özgün satırı saklayın veya geri yükleyin. Farklılarsa düzeltilmiş ödemenin yeni dışa aktarma dosyasında olduğunu doğrulayın. Ardından, düzeltilmiş satırı içe aktarmadan önce Koinly'deki eski satırı kalıcı olarak silin. Sadece değerleme değiştiyse normal silme işlemi içe aktarmayı engelleyebilir.

Her Koinly dosyası tek bir muhasebe esası kullanır. Nakit esası dosyası ödemeleri, tahakkuk esası dosyası ise kazançları içerir. İki dosyayı aynı Koinly hesabına içe aktarmayın. Birden fazla kaynak aynı sağlayıcı hesabını okuyorsa tahakkuk esası dosyasında kazancın iki kez sayılıp sayılmadığını kontrol edin.

Nakit esası dosyasını içe aktarmadan önce, Koinly'nin zaten eşitlediği cüzdanlara yapılan ödemeleri Description sütunundaki hizmet kimliğiyle bulun. Her ödemeyi ayrı bir eşitlenmiş para girişiyle eşleştirin. UTC tarihini ve saatini, coin'i ve tutarı karşılaştırın. Eşleşme kesin değilse, Koinly işlemi transfer olarak gösteriyorsa veya yatırılan tutar farklıysa CSV satırını saklayın ve içe aktarmadan önce kayıtları karşılaştırıp farkı giderin.

Eşleşen ödemenin CSV'de Net Worth Amount değeri varsa bu tutarı ve para birimini eşitlenen para girişinin değeriyle karşılaştırın. Değer farklıysa veya yoksa ve CSV'deki değerlemeyi kullanmak istiyorsanız para girişinin toplam değerini CSV'de belirtilen para birimiyle girin. [Koinly'de değer belirleme](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Eşleşen bir satırı CSV'den kaldırmadan önce eşitlenen para girişini Koinly'de etiketleyin ve gelir olarak göründüğünü kontrol edin. Ardından CSV'den yalnızca eşleşen satırları kaldırın. Bu ödemeyi Koinly'ye daha önce içe aktardıysanız yinelenen CashPilot satırını oradan silin.

Koinly, PayPal'a yapılan bir USD ödemesi gibi itibari para yatırmalarında bir etiketi reddedebilir. Bu durumda o satırı gelir olarak saymaz. Koinly'nin gelir raporunu kontrol edin ve Koinly itibari para gelirini dışarıda bırakırsa onu CashPilot CSV'den alın.

Dosyayı bir Koinly cüzdanına özel CSV dosyası olarak içe aktarın. Henüz Koinly hesabınız yok mu? CashPilot [referans bağlantısı](https://koinly.io/?via=FFF185D5) üzerinden kaydolabilirsiniz (size hiçbir maliyeti yoktur; Koinly ücretli planlarda projeye komisyon öder) ya da doğrudan [koinly.io](https://koinly.io) adresine gidebilirsiniz.

## Başka bir araca aktarma { #import-into-another-tool }

İçe aktarmadan önce CSV'yi aracın biçimine dönüştürün. Önce muhasebe esasınıza uygun satırları seçin. Aracın zaten senkronize ettiği bir cüzdanın ödeme satırlarını atlayın.

### rotki { #rotki }

Generic Events'i şu başlıklarla kullanın.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Type'ı Income'a, Location'ı external'a ayarlayın. rotki, bir olayı tanımladıklarında Deposit, Withdrawal, Loss, Spend ve Staking türlerini de kabul eder. coin'i Currency'ye, amount'u Amount'a ve service'i Description'a eşleyin. rotki'nin varlık tanımlayıcısı coin kodundan farklıysa onu kullanın. date'i milisaniye cinsinden bir UTC Unix zaman damgasına dönüştürün. İki ücret alanını da boş bırakın. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

**Format** (Biçim) içinde bir Koinly biçimi seçin. Bkz. [Koinly dosyası](#koinly-file). Bunun yerine CashPilot CSV'yi elle eşlemek için Universal şablonunun zorunlu sütunlarını kullanın.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Date'i UTC'de YYYY-MM-DD HH:mm:ss biçiminde yazın. Received Amount'u amount'tan, Received Currency'yi coin'den ayarlayın. İki Sent alanını da boş bırakın. Bilinen değerler için local_value ve local_currency'yi isteğe bağlı Net Worth Amount ve Net Worth Currency sütunlarına eşleyin. Uygun olduğunda mining veya reward için Tag sütununu kullanın. Description ve TxHash isteğe bağlıdır. [Koinly Universal şablonu](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Henüz Koinly hesabınız yok mu? CashPilot [referans bağlantısı](https://koinly.io/?via=FFF185D5) üzerinden kaydolabilirsiniz (size hiçbir maliyeti yoktur; Koinly ücretli planlarda projeye komisyon öder) ya da doğrudan [koinly.io](https://koinly.io) adresine gidebilirsiniz.

### CoinTracking { #cointracking }

Gelir satırlarını CoinTracking'in normal CSV biçimine dönüştürün. Custom Importer her iki tarafta da işlem alanları ister, oysa bir gelir satırının yalnızca alış tarafı vardır. [CoinTracking Custom Importer gereksinimleri](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Type'ı uygun olduğu şekilde Income veya Mining olarak ayarlayın. amount'u Buy Amount'a, coin'i Buy Currency'ye ve service'i Comment'e eşleyin. Sell alanlarını boş bırakın. Date'i DD.MM.YYYY HH:MM:SS biçiminde yazın. Dışa aktarım UTC gününü verir, bu yüzden saat için 00:00:00 kullanın. Hesabınızın dilindeki tür etiketlerini kullanın. [CoinTracking normal CSV biçimi](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Henüz CoinTracking hesabınız yok mu? Bu kayıt bağlantısı size her ücretli planda %10 indirim sağlar: https://cointracking.info?ref=G962413. Bu bir referans bağlantısıdır. CoinTracking, ödediğiniz tutarın %20'sini CashPilot projesine öder ve bu size daha fazlasına mal olmaz.
