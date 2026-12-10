---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

Kullanmadığınız internet bant genişliğini paylaşın ve pasif gelir elde edin. Honeygain, web istihbaratı, içerik dağıtımı ve pazar araştırması trafiğini bağlantınız üzerinden yönlendirir. 12 milyonu aşkın kullanıcısı ve 1 milyonu aşkın tamamlanmış ödemesiyle en köklü bant genişliği paylaşım platformlarından biridir.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $5 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | $20 |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | PayPal, Kripto |

> Konuma göre değişir. ABD/AB IP'leri daha fazla kazandırır. Hesap başına en fazla 10 cihaz.

## Para çekme { #cashing-out }

Asgari tutar $20'dır (20.000 kredi). İki seçenek vardır: Tipalti üzerinden PayPal, yaklaşık %15 ücretle; ya da ücretsiz olarak bir JumpTask cüzdanına ödenen JumpTask kredileri. Talep için e-postayla gönderilen 6 haneli bir kod gerekir. İlk PayPal ödemesi, size e-postayla gönderilen bağlantıdan Tipalti'ye kaydolana kadar "waiting for details" (ayrıntılar bekleniyor) durumunda kalır. Bu bağlantı yalnızca bir kez çalışır; bu yüzden işlemi tek seferde tamamlayabileceğiniz ve telefonunuz yanınızdayken açın: parola belirledikten sonra Tipalti bir cep telefonu numarasını SMS ile doğrulatır (kodların süresi birkaç dakika içinde dolar), ardından adınızı, adresinizi, ülkenizi, doğum tarihinizi ve PayPal adresinizi sorar. Tipalti ödeme başına $2,02 ücret alır; %1,9-3 arasındaki para birimi dönüştürme ücretinden kaçınmak için USD seçin. Ödeme 2 iş günü içinde yapılır. Ödeme Tipalti'yi beklese bile talepte bulunduğunuz anda bakiye hesabınızdan çıkar. Cihazı 30 gün boyunca hatırlama seçeneğini işaretlemediğiniz sürece sonraki her Tipalti oturum açışında yeni bir SMS kodu gönderilir. Ekim 2026'da Tipalti, İspanya'daki bir alıcıdan vergi formu istemedi.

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

Konteyner, dashboard.honeygain.com adresinde kullandığınız e-posta ve parolayla oturum açar. CashPilotClub'ın kazanç toplayıcısı aynı ikisini **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altında kullanır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Honeygain** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. E-postanızı ve parolanızı girin, ardından **Deploy Honeygain** düğmesine tıklayın.

## Bir kopya iş almayı bıraktığında { #when-one-copy-stops-getting-work }

Diğer kopyalarınız çalışmaya devam ederken bir Honeygain kopyası bağlı kalabilir ve günlerce neredeyse hiç trafik almayabilir. Konteyneri çalışır, günlüğü normal görünür ve bakiyeniz diğer kopyalardan büyümeye devam eder; bu yüzden başka hiçbir şey sorunu göstermez.

İki veya daha fazla kopya çalıştırıyorsanız CashPilotClub her kopyanın gönderdiği trafiği karşılaştırır. Bir kopya art arda 12 saat boyunca diğer kopyaların medyanının %5'inden az trafik gönderdiğinde CashPilotClub zil simgesinde ve bildirimlerinizde sizi uyarır. O saatlerin her birinde medyanın da saatte en az 10 MB olması gerekir; böylece tüm kopyaların sakin olduğu bir dönem uyarı oluşturmaz. Kopya yeniden trafik taşıdığında uyarı kalkar. CashPilotClub kopyayı kendiliğinden yeniden başlatmaz. Günlüklerine bakın ve durma sürerse panodan yeniden başlatın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `honeygain/honeygain`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Evet | Hayır | Honeygain hesabınızın e-postası |
| `HONEYGAIN_PASSWORD` | Password | Evet | Evet | Honeygain hesabınızın parolası |
| `HONEYGAIN_DEVICE_NAME` | Device name | Hayır | Hayır | Honeygain panonuzda gösterilen ad (varsayılan: `cashpilot-{hostname}`) |
