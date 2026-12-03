---
source_hash: 47c31afd6ef6
---
# Zincir üstü ödeme bakiyeleri { #on-chain-payout-balances }

Herkese açık bir ödeme adresindeki bakiyeyi görmek için **Payouts** (Ödemeler) sayfasını açın.
Bitcoin [mempool.space](https://mempool.space/docs/api/rest), Kaspa ise
[api.kaspa.org](https://api.kaspa.org/docs) kullanır. Ethereum, Polygon ve Solana herkese açık
RPC düğümleri kullanır. CashPilot bu adresleri bir anahtar olmadan okuyabilir.

| Gördüğünüz | Anlamı |
|---|---|
| Bir tutar | Gezgin bir bakiye bildirdi. Bildirilen sıfır, sıfır olarak görünür. Kaynağı görmek için imleci tutarın üzerine getirin. |
| Bekliyor | Bitcoin'de gezgin onaylanmamış bir değişiklik görüyor. Artı, gelen fon anlamına gelir. Eksi, fonların harcandığı anlamına gelir. Onaylanmış tutar ayrıca gösterilir. |
| Kontrol edilemedi | Gezgin yanıt vermedi veya CashPilot'un okuyamadığı veriler gönderdi. |
| Adres geçerli değil | Adres biçim kontrolünden geçemedi. CashPilot isteği atladı. |
| Gizli zincir | Bir Monero bakiyesini okumak için özel görüntüleme anahtarınız gerekir. Bakiyeyi cüzdanınızda kontrol edin. CashPilot bu anahtarı sizden hiçbir zaman istemez. |
| Bir tire | Bu satır için bir adres veya okuyucu yok ya da sorgu kapalı. Sorguyu bir ayar kapattığında, hangisi olduğunu görmek için imleci tirenin üzerine getirin. |

Kaspa'nın herkese açık uç noktası tek bir bakiye bildirir. Ayrı bir bekleyen
tutar sağlamaz.

Zincir üstü sütunu, adresteki bakiyeyi şu anki haliyle gösterir. Başka kaynaklardan
gelen transferleri de içerebilir. Havuzun ödenmemiş bakiyesi, havuzun sizin için hâlâ
tuttuğu tutarı gösterir. Lightning üzerinden yapılan bir OCEAN ödemesi zincir üstü
bakiyede görünmez. Bakiye ayrıca hangi transferlerin havuzunuzdan geldiğini söyleyemez.

## Adrese ne ulaştı { #what-arrived-at-the-address }

Bakiyenin altında her satır, adrese şimdiye kadar herhangi bir şey ulaşıp ulaşmadığını da
söyler. Düşük bir bakiye hiçbir şey kanıtlamaz: paranızı taşımak tam da böyle görünür.
Bu yüzden CashPilot bunun yerine gelen transferleri okur. Bu, adresi tanımlar. Bir hizmetin
size ödeme borçlu olup olmadığına karar vermez.

| Gördüğünüz | Anlamı |
|---|---|
| Transferler ulaştı | Adrese en az bir değerli transfer ulaştı. Kimin gönderdiğini veya değerinin ne olduğunu göstermez. |
| Henüz bir şey alınmadı | Gezgin adresin tüm geçmişini listeledi ve hiçbir zaman bir şey gelmedi. Bu, bir hizmet ödeme eşiğinize ulaşmadan önce ya da yalnızca siz istediğinizde ödeme yapan bir hizmet için normaldir. |
| Gelenler kontrol edilmedi | Gezgin başarısız oldu, geçmiş bir sayfadan uzun, bir ödeme hâlâ onaylanmamış ya da bu zincir için yanıt verebilecek bir gezgin yok. Nedenini görmek için imleci üzerine getirin. |

Bitcoin bir anahtar olmadan yanıt verir. Ethereum ve Polygon, `CASHPILOT_ETHERSCAN_API_KEY`
içinde kendi [Etherscan API anahtarınızı](https://etherscan.io/apis) gerektirir, çünkü
herkese açık RPC düğümleri transferleri listeleyemez. CashPilot paylaşılan bir anahtarla
gelmez. Bu durumda Etherscan, hangi adresleri kontrol ettiğinizi hesabınıza bağlı olarak görür.

Ethereum ve Polygon'da CashPilot, Etherscan'in adres için tuttuğu her listeyi okur: token
transferleri (ERC-20, ERC-721 ve ERC-1155), düz ve dahili işlemler, blok ödülleri ve
Ethereum'da ayrıca uncle ödülleri ve doğrulayıcı çekimleri. Adresten kendisine yapılan bir
transfer sayılmaz. Hiçbir gezginin listelemediği bir alacak vardır: bir token sözleşmesi,
sözleşme oluşturulurken bir adrese transfer kaydı olmadan token verebilir. Hiçbir hizmet bu
şekilde ödeme yapmaz.

Kaspa, adreste bir bakiye olduğunda yalnızca "Transferler ulaştı" gösterir: herkese açık
gezginine bir adresin tüm geçmişini listeleme konusunda güvenilemez. Solana kontrol edilmeden
kalır: bir token ödemesi, adresin kendi geçmişinin listelemediği ayrı bir token hesabına düşer.

Boş bir `CASHPILOT_ONCHAIN_URL_<CHAIN>`, o zincir için bu kontrolü de kapatır.

## Sorgunun nereye gideceğini seçin { #choose-where-the-lookup-goes }

Her sorgu, herkese açık ödeme adresinizi ve arayüz sunucusunun IP'sini gezginle paylaşır.
Gezgin, aynı IP'den kontrol ettiğiniz adresleri birbirine bağlayabilir.

Kendi düğümünüzü çalıştırıyorsanız temel URL'yi arayüz konteynerinin ortamında ayarlayın.
Varsayılanı kullanmak için değişkeni ayarlamadan bırakın. O zincir için sorguyu kapatmak
için değişkeni boş bir değere ayarlayın.

Örneğin, arayüz hizmeti için bir Compose geçersiz kılma dosyası şunu içerebilir:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Bitcoin veya Kaspa'yı yapılandırırken Esplora veya Kaspa API temel URL'sini kullanın.
Bitcoin uç noktası, bir Bitcoin havuzunun [beklenen kazancı](fleet.md#running-costs)
için ağ zorluğunu ve blok ödüllerini de verir. Bu okuma bir mempool arka ucu
(onun `/v1/mining` API'si) gerektirir; yalın bir Esplora sunucusu yalnızca bakiye
sorgusunu yanıtlar ve havuzun satırı bu durumda beklenen bir tutar göstermez.
Ethereum, Polygon ve Solana için ilgili değişkenleri,
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` veya
`CASHPILOT_ONCHAIN_URL_SOLANA` değerini bir düğümün RPC URL'sine ayarlayın. Kimlik bilgisi,
sorgu dizesi veya parça içermeyen bir HTTP ya da HTTPS URL'si kullanın. Değişikliği,
arayüz konteynerini yeni ortamla yeniden oluşturarak uygulayın.
