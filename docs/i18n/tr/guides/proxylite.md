---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

ProxyLite, doğrulanmış kuruluşlarla bant genişliği paylaşarak internet trafiğinizden para kazanmanızı sağlar. Hem konut hem de VPS/veri merkezi bağlantılarında çalışır. Panodan yalnızca bir kullanıcı kimliği gerektiren basit bir kurulumu vardır.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Asgari ödeme | 1.000 jeton (10 RUB); Belarus kartları 30.000 jeton (300 RUB) |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Sberbank, telefon yüklemesi (Rusya ve belirli BDT ülkeleri), YooMoney, Visa/Mastercard/Belcard (BY) |

> Kurulumdan önce para çekme seçeneklerini kontrol edin. Hesabımızda (2026-12-31 tarihinde kontrol edildi, 100 jeton = 1 RUB) yalnızca dört seçenek görünüyordu: Sberbank (en az 1.000 jeton / 10 RUB, %0 ücret, sadece Rusya Federasyonu vatandaşları), Rusya, Belarus, Kazakistan ve belirli BDT ülkeleri için telefon yüklemesi (en az 1.000 jeton / 10 RUB; bazı BDT ülkelerinde 3.000 jeton / 30 RUB, %0 ücret), YooMoney (en az 1.000 jeton / 10 RUB, %0 ücret, tüm ülkelerin vatandaşlarına açık) ve Belarus Visa/MasterCard/Belcard kartları (en az 30.000 jeton / 300 RUB, %0 ücret veya BNB ve BSB dışındaki bankalar için 1,5 BYN, BYN'ye çevrilir). ProxyLite ana sayfasında hâlâ PayPal, kripto (Bitcoin) ve Payeer yer alıyor ve SSS bölümünde QIWI geçiyor, ancak bunların hiçbiri hesabımızda görünmedi.

> Konut IP'leri daha fazla kazandırır. VPS/veri merkezi bağlantıları daha düşük ücretlerle kabul edilir.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Hayır |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, Linux |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[ProxyLite](https://proxylite.ru/?r=KMUPRZIZ) üzerinden kaydolun. Bağlantıyı açın, ardından uygulamayı kurmadan önce aynı tarayıcı penceresindeki sitede Google veya VK ile oturum açın; böylece referans korunur.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

1. adımda kaydolduktan sonra User ID'niz ProxyLite panonuzda görünür. Sayısal bir kimliktir (ör. `521465`).

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilotclub }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **ProxyLite** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. User ID'nizi yapıştırın, ardından **Deploy ProxyLite** düğmesine tıklayın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `proxylite/proxyservice`
- **Platformlar:** linux/amd64

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Evet | Hayır | ProxyLite hesap kimliğiniz (kayıttan sonra ProxyLite panonuzda gösterilir) |
