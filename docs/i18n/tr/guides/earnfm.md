---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

Earn.fm, internet bant genişliğinizi paylaştığınız için size ödeme yapar. Panodan alınan bir UUID API anahtarıyla kimlik doğrular. Basit bir dağıtıma sahip hafif Docker imajıdır.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $3 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | $15 |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Kripto, PayPal, Hediye kartı, Banka |

> Görece yeni bir platform. Kazançlar konuma ve bant genişliğinin kullanılabilirliğine göre değişir.

## Para çekme { #cashing-out }

Asgari tutar $15'tir. Yöntemler: BEP20 veya Polygon üzerinde USDT ($1 ücret) ya da TRC20 ($3 ücret), PayPal, $15'ten başlayan Amazon veya Starbucks hediye kartları ya da aktarım ücretleri düşülerek $1.000'dan başlayan banka havalesi. İlk ödemeden önce ödeme makbuzlarında kullanılan bir fatura profili (yasal ad ve adres) doldurursunuz.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Tercih edilir; VPS/veri merkezine izin verilir |
| IP başına cihaz | 1 |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Linux |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[Earn.fm](https://earn.fm/ref/GEISYB91) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. API anahtarınızı alın { #2-get-your-api-key }

Kaydolduktan sonra [app.earn.fm](https://app.earn.fm) > Account Settings yoluna gidin ve UUID API anahtarınızı kopyalayın.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Earn.fm** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. API anahtarınızı yapıştırın ve **Deploy Earn.fm** düğmesine tıklayın.

API anahtarı yalnızca istemciyi çalıştırır. Bakiyenizi CashPilotClub panosunda görmek için Earn.fm e-postanızı ve parolanızı **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altına ekleyin.

## Filo operatörleri (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm, daha büyük filolar için **Fleetshare** adlı bir tedarikçi katmanı da sunar. Fleetshare, CashPilotClub kataloğunda bir hizmet olarak listelenmez: ekip tarafından elle onay, çevrimiçi KYC ve imzalı bir tedarikçi sözleşmesi gerektirir; ayrıca konteyner imajı ana makine ağını kullanır ve CashPilotClub'ın ağ yalıtımı ve sabitlenmiş imaj varsayılanlarıyla çelişen Watchtower'ı çeker. Uygun bir filoyu doğrudan işletiyorsanız [Fleetshare ön koşullarına](https://docs.fleetshare.ch/get-started/prerequisits/) bakın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `earnfm/earnfm-client`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Evet | Evet | app.earn.fm > Account Settings yolundaki UUID API anahtarı |
