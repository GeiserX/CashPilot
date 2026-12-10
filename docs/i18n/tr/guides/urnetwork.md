---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

URnetwork, merkeziyetsiz bir VPN ve bant genişliği paylaşım ağıdır. Topluluk sağlayıcısı olarak bant genişliği sunarak kazanırsınız. Sağlayıcı konteyneri, hesabınızın e-postası ve parolasıyla kimlik doğrular (ikili dosyanın `auth-provide` alt komutu), oturum JWT'sini `urnetwork-data` biriminde saklar ve elle belirteç çıkarmaya gerek kalmadan hizmet vermeye başlar.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $5 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | Belirtilmemiş |
| Ödeme sıklığı | Epoch başına (haftalık), talep edilerek |
| Ödeme yöntemleri | Kripto (Bittensor üzerinde SN25α) |

> VPS ve konut bağlantılarında çalışır. 2026-10-06'dan beri haftalık epoch başına SN25α (Bittensor alt ağı 25) ile ödeme yapar. Çoklu IP kurulumları için proxy modunu destekler.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Hayır |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Linux |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[URnetwork](https://ur.io/c?bonus=1Q3G19) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

Sağlayıcı, normal URnetwork hesabınızla, yani [ur.io](https://ur.io) adresinde kullandığınız e-posta ve parolayla oturum açar. Hesabınız yok mu? [ur.io](https://ur.io/c?bonus=1Q3G19) üzerinden kaydolun. Hesabı Google veya Apple ile oturum açarak oluşturduysanız önce bir parola belirleyin: arayüzsüz sağlayıcının bir SSO akışı yürütebileceği tarayıcısı yoktur.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **URnetwork** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. E-postanızı ve parolanızı girip **Deploy URnetwork** düğmesine tıklayın. Sağlayıcı ilk başlatmada kimlik doğrular (günlüğünde `Jwt written to /root/.urnetwork/jwt`), oturumu `urnetwork-data` biriminde tutar ve hizmet vermeye başlar.

### 4. Ödemenizi alın { #4-get-paid }

URnetwork, sağlayıcılara Bittensor alt ağı 25'in token'ı olan SN25α ile ödeme yapar. Settlement v2 kredileri son kullanma tarihi olmadan birikir.

1. [ur.io/app/account/earnings](https://ur.io/app/account/earnings) adresinde oturum açın. pay.ur.io portalı abonelikler içindir, ödemeler için değil.
2. Bittensor coldkey'inizi bağlayın ve ödeme onayı verin.
3. Otomatik ödemeyi bekleyin ya da sayfa uygun olduğunuzu gösterdiğinde **Claim now** (Şimdi talep et) seçeneğini kullanın. URnetwork her iki seçeneğin de ağ ücretini karşılar.

Doğrudan talep etmek için TAO bulunan bir EVM gas anahtarı kullanın. SN25α coldkey'inize gider. [URnetwork settlement API](https://ur.io/docs/api/other)

> **URnetwork'ü daha önce dağıttınız ama hiç kazandırmadı mı?** Bu düzeltmeden önceki CashPilotClub sürümleri, sağlayıcı ikili dosyasının hiç okumadığı bir `UR_AUTH_TOKEN` değişkeni istiyordu; bu yüzden konteyner kimlik doğrulaması olmadan çalışıyordu (sorun #344). CashPilotClub'ı yükseltin, ardından URnetwork'ü katalogdan e-postanız ve parolanızla yeniden **Deploy** edin.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `bringyour/community-provider:g4-latest` ([sağlayıcı belgelerinin](https://docs.ur.io/provider) en kararlı olarak adlandırdığı sürüm kanalı)
- **Platformlar:** linux/amd64, linux/arm64

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Evet | Hayır | URnetwork hesabınızın e-postası (ur.io oturum açma) |
| `UR_PASSWORD` | Password | Evet | Evet | URnetwork hesabınızın parolası (boşluksuz); `auth-provide` tarafından kullanılır, oturum birimde kalıcıdır |
