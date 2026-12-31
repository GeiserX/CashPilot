---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

> **Uyarı: Honeygain hesabınızı askıya alabilir ve bakiyenizi silebilir.** [Yardım merkezi](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended), otomatik bir sistemin hesapları askıya aldığını, Honeygain’in buna hangi etkinliğin yol açtığını söylemeyeceğini ve kredilerin silindiğini belirtir. Kasım ve Aralık 2026’da üç [Trustpilot](https://www.trustpilot.com/review/honeygain.com) kullanıcısı para çekmeye çalışırken askıya alma veya engel yaşadığını bildirdi. Honeygain 22 Aralık 2026’da kendi hesabımızı uyarı vermeden engelledi ve [itirazımız](../research/our-payouts.md#honeygain-account-suspension) 25 Aralık itibarıyla hâlâ açıktı. Önceki üç ödememiz ise sorunsuz ulaştı.
>
> **Görüşümüz:** Honeygain’i önermiyoruz. Bir hesap ve bakiyesi kaybedilmeden önce vakaya bir insanın bakması gerektiğini düşünüyoruz. Yine de kullanacaksanız IP adresi başına bir cihaz çalıştırın, VPN veya proxy kullanmayın ve asgari tutara ulaşır ulaşmaz çekim yapın. Bkz. [Hesabınız askıya alınırsa](#if-your-account-is-suspended).

## Açıklama { #description }

Kullanmadığınız internet bant genişliğini paylaşın ve pasif gelir elde edin. Honeygain, web istihbaratı, içerik dağıtımı ve pazar araştırması trafiğini bağlantınız üzerinden yönlendirir. Honeygain bir hesabı otomatik olarak askıya alabilir ve içindeki kredileri silebilir. Kaydolmadan önce bu rehberi okuyun.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Asgari ödeme | $20 (Honeygain modu / PayPal); JumpTask ile $0,50 (ilk ödeme $1) |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | PayPal, Hediye kartı, Kripto |

> Konuma göre değişir. ABD/AB IP'leri daha fazla kazandırır. Hesap başına en fazla 10 cihaz.

## Para çekme { #cashing-out }

Ayrı asgari tutarlara sahip iki mod bulunur. Honeygain modunda asgari tutar $20’dir (20.000 kredi); Tipalti üzerinden PayPal’a (yaklaşık %15 ücretle) ödenir veya JumpTask’a aktarılır. JumpTask modunda kazançlar Honeygain aktarım ücreti olmadan sabit kurlu JumpTask kredisi (1.000 kredi = $1,00) olarak birikir ve GIFQ (`redeem.gifq.com`) üzerinden hediye kartı, ön ödemeli cüzdan veya kripto (Bitcoin, Ethereum, Tron, USDC) olarak $0,50’den itibaren çekilir (ilk ödeme için $1; bazı seçenekler daha yüksek bir asgari tutar belirler). Bir Honeygain ödeme talebi için e-postayla gönderilen 6 haneli bir kod gerekir. İlk PayPal ödemesi, size e-postayla gönderilen bağlantıdan Tipalti'ye kaydolana kadar "waiting for details" (ayrıntılar bekleniyor) durumunda kalır. Bu bağlantı yalnızca bir kez çalışır; bu yüzden işlemi tek seferde tamamlayabileceğiniz ve telefonunuz yanınızdayken açın: parola belirledikten sonra Tipalti bir cep telefonu numarasını SMS ile doğrulatır (kodların süresi birkaç dakika içinde dolar), ardından adınızı, adresinizi, ülkenizi, doğum tarihinizi ve PayPal adresinizi sorar. Tipalti ödeme başına $2,02 ücret alır; %1,9-3 arasındaki para birimi dönüştürme ücretinden kaçınmak için USD seçin. Ödeme 2 iş günü içinde yapılır. Ödeme Tipalti'yi beklese bile talepte bulunduğunuz anda bakiye hesabınızdan çıkar. Cihazı 30 gün boyunca hatırlama seçeneğini işaretlemediğiniz sürece sonraki her Tipalti oturum açışında yeni bir SMS kodu gönderilir. Ekim 2026'da Tipalti, İspanya'daki bir alıcıdan vergi formu istemedi.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Evet |
| IP başına cihaz | 1 |
| Hesap başına cihaz | 10 |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Linux, Android |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

Konteyner, Honeygain hesabınızın e-postası ve parolasıyla oturum açar. CashPilotClub'ın kazanç toplayıcısı aynı ikisini **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altında kullanır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilotclub }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Honeygain** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. E-postanızı ve parolanızı girin, ardından **Deploy Honeygain** düğmesine tıklayın.

## Bir kopya iş almayı bıraktığında { #when-one-copy-stops-getting-work }

Diğer kopyalarınız çalışmaya devam ederken bir Honeygain kopyası bağlı kalabilir ve günlerce neredeyse hiç trafik almayabilir. Konteyneri çalışır, günlüğü normal görünür ve bakiyeniz diğer kopyalardan büyümeye devam eder; bu yüzden başka hiçbir şey sorunu göstermez.

İki veya daha fazla kopya çalıştırıyorsanız CashPilotClub her kopyanın gönderdiği trafiği karşılaştırır. Bir kopya art arda 12 saat boyunca diğer kopyaların medyanının %5'inden az trafik gönderdiğinde CashPilotClub zil simgesinde ve bildirimlerinizde sizi uyarır. O saatlerin her birinde medyanın da saatte en az 10 MB olması gerekir; böylece tüm kopyaların sakin olduğu bir dönem uyarı oluşturmaz. Kopya yeniden trafik taşıdığında uyarı kalkar. CashPilotClub kopyayı kendiliğinden yeniden başlatmaz. Günlüklerine bakın ve durma sürerse panodan yeniden başlatın.

## Hesabınız askıya alınırsa { #if-your-account-is-suspended }

Honeygain itirazları kabul eder. [Askıya alma sayfası](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) forma bağlantı verir ve her itirazın vaka bazında incelendiğini söyler.

Avrupa Birliği’ndeyseniz [GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) size yazılı olarak kullanabileceğiniz haklar da tanır:

- **Madde 15**, bir şirketin hakkınızda tuttuğu kişisel verilerin bir kopyasını istemenize olanak tanır. Karar için Madde 22 geçerliyse, kullanılan mantığa ilişkin anlamlı bilgileri de kapsar.
- **Madde 22**, yalnızca otomatik işlemeye dayanan ve sizin için hukuki ya da benzer ölçüde önemli sonuçlar doğuran kararları kapsar. Örneğin bir sözleşmenin kararı gerektirdiği durumlarda istisnaları vardır. Bu durumda bile bir insanın devreye girmesini isteyebilir, görüşünüzü bildirebilir ve karara itiraz edebilirsiniz.

Askıya alınan bir hesabın böyle bir karar sayılıp sayılmadığı duruma bağlıdır. Honeygain’in askıya alma işlemleri hakkında karar vermiş bir makam bilmiyoruz. Honeygain’in [gizlilik politikası](https://www.honeygain.com/privacy-policy/), yalnızca otomatik işlemeye dayalı hukuki sonuç doğuran kararlar almadığını ve algoritmalarının işaretlediği etkinliklerin insan incelemesine gittiğini söyler. Yardım merkezi ise sistemin hesabı otomatik olarak askıya aldığını söyler. Her iki sayfayı 25 Aralık 2026’da kontrol ettik.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `honeygain/honeygain`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Evet | Hayır | Honeygain hesabınızın e-postası |
| `HONEYGAIN_PASSWORD` | Password | Evet | Evet | Honeygain hesabınızın parolası |
| `HONEYGAIN_DEVICE_NAME` | Device name | Hayır | Hayır | Honeygain panonuzda gösterilen ad (varsayılan: `cashpilot-{hostname}`) |
