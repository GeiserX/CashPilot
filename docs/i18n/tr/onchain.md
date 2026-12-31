---
source_hash: 4eb0eb15c543
---
# Zincir üstü ödeme bakiyeleri { #on-chain-payout-balances }

Herkese açık bir ödeme adresindeki bakiyeyi görmek için **Payouts** (Ödemeler) sayfasını açın.
Bitcoin [mempool.space](https://mempool.space/docs/api/rest), Kaspa ise
[api.kaspa.org](https://api.kaspa.org/docs) kullanır. Ethereum, Polygon ve Solana herkese açık
RPC düğümleri kullanır. CashPilotClub bu adresleri bir anahtar olmadan okuyabilir.

| Gördüğünüz | Anlamı |
|---|---|
| Bir tutar | Gezgin bir bakiye bildirdi. Bildirilen sıfır, sıfır olarak görünür. Kaynağı görmek için imleci tutarın üzerine getirin. |
| Bekliyor | Bitcoin'de gezgin onaylanmamış bir değişiklik görüyor. Artı, gelen fon anlamına gelir. Eksi, fonların harcandığı anlamına gelir. Onaylanmış tutar ayrıca gösterilir. |
| Kontrol edilemedi | Gezgin yanıt vermedi veya CashPilotClub tarafından okunamayan veriler gönderdi. |
| Adres geçerli değil | Adres biçim kontrolünden geçemedi. CashPilotClub isteği atladı. |
| Gizli zincir | Bir Monero bakiyesini okumak için özel görüntüleme anahtarınız gerekir. Bakiyeyi cüzdanınızda kontrol edin. CashPilotClub bu anahtarı sizden hiçbir zaman istemez. |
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
Bu yüzden CashPilotClub bunun yerine gelen transferleri okur. Bu, adresi tanımlar.
Sayfa yalnızca tek bir durumda daha ileri gider ve bir ödemenin gecikmiş göründüğünü
söyler (aşağıya bakın).

| Gördüğünüz | Anlamı |
|---|---|
| Transferler ulaştı | Adrese en az bir değerli transfer ulaştı. Kimin gönderdiğini veya değerinin ne olduğunu göstermez. |
| Henüz bir şey alınmadı | Gezgin adresin tüm geçmişini listeledi ve hiçbir zaman bir şey gelmedi. Bu, bir hizmet ödeme eşiğinize ulaşmadan önce ya da yalnızca siz istediğinizde ödeme yapan bir hizmet için normaldir. |
| Gelenler kontrol edilmedi | Gezgin başarısız oldu, geçmiş bir sayfadan uzun, bir ödeme hâlâ onaylanmamış ya da bu zincir için yanıt verebilecek bir gezgin yok. Nedenini görmek için imleci üzerine getirin. |

Bitcoin bir anahtar olmadan yanıt verir. Ethereum ve Polygon, `CASHPILOT_ETHERSCAN_API_KEY`
içinde kendi [Etherscan API anahtarınızı](https://etherscan.io/apis) gerektirir, çünkü
herkese açık RPC düğümleri transferleri listeleyemez. CashPilotClub paylaşılan bir anahtarla
gelmez. Bu durumda Etherscan, hangi adresleri kontrol ettiğinizi hesabınıza bağlı olarak görür.

Ethereum ve Polygon'da CashPilotClub, Etherscan'in adres için tuttuğu her listeyi okur: token
transferleri (ERC-20, ERC-721 ve ERC-1155), düz ve dahili işlemler, blok ödülleri ve
Ethereum'da ayrıca uncle ödülleri ve doğrulayıcı çekimleri. Adresten kendisine yapılan bir
transfer sayılmaz. Hiçbir gezginin listelemediği bir alacak vardır: bir token sözleşmesi,
sözleşme oluşturulurken bir adrese transfer kaydı olmadan token verebilir. Hiçbir hizmet bu
şekilde ödeme yapmaz.

Kaspa, adreste bir bakiye olduğunda yalnızca "Transferler ulaştı" gösterir: herkese açık
gezginine bir adresin tüm geçmişini listeleme konusunda güvenilemez. Solana kontrol edilmeden
kalır: bir token ödemesi, adresin kendi geçmişinin listelemediği ayrı bir token hesabına düşer.

Boş bir `CASHPILOT_ONCHAIN_URL_<CHAIN>`, o zincir için bu kontrolü de kapatır.

### Bir ödeme gecikmiş göründüğünde { #when-a-payout-looks-overdue }

Bir satır ayrıca **ödeme gecikmiş görünüyor** diyebilir. CashPilotClub bunu yalnızca aşağıdaki
dört koşulun tümü doğru olduğunda gösterir:

- Hizmet, bakiyeniz bir minimumu geçtiğinde kendiliğinden ödeme yapar ve bu minimumu
  değiştiremezsiniz. Bugün böyle tek hizmet OCEAN'dır. Kendi eşiğinizi seçtiğiniz bir havuz
  bu uyarıyı hiçbir zaman göstermez: bakiyesi, vadesi gelmiş hiçbir şey yokken kataloğun
  minimumunun üzerinde kalabilir.
- Ödeme adresine şimdiye kadar hiçbir şey ulaşmadı ve gezgin adresin tüm geçmişini
  listeledi.
- Koşulu sağlayan okumalar, ilk okumanın tarihinden en yeni okumanın tarihine kadar
  ölçüldüğünde en az 7 takvim gününe (UTC) yayılır. Her tarihte CashPilotClub tarafından
  okunan en düşük bakiye bu minimumun üzerindeydi. Bunun için art arda en az 8 günlük okuma
  gerekir. Tam olarak minimumda olan bir gün sayılmaz. En yeni okuma bugünden veya dünden
  olmalıdır.
- Bakiye bu günler boyunca arttı. Yalnızca olduğu yerde kalan bir bakiye yeni kazanç
  göstermez, bu yüzden CashPilotClub bir ödemenin vadesinin gelip gelmediğini anlayamaz.

CashPilotClub en yeni okumadan geriye doğru sayar. Okuma olmayan bir gün, başka bir adres için
bir okuma, başka bir para biriminde bir okuma veya bakiyede bir düşüş sayımı bitirir ve o
noktadan öncesinin hiçbir önemi kalmaz. Bakiye, para çıkana kadar yalnızca artar; bu yüzden
bir düşüşten sonra hafta yeniden başlar. Yalnızca bu sunucunun kendi okumaları sayılır:
worker'lardan içe aktarılan bakiyeler sayılmaz. CashPilotClub adresi ve günün en düşük
bakiyesini kaydetmeye başlamadan önceki okumalar da sayılmaz; bu yüzden uyarı ancak bir
haftalık yeni okumadan sonra görünebilir. Aynı veriler üzerinde daha eski bir CashPilotClub
çalıştırıp ardından yeniden yükselttiğinizde de aynısı geçerlidir: eski sürüm bu kayıtları
tutmaz, bu yüzden CashPilotClub onları unutur ve haftayı yeniden başlatır.

Uyarıyı göstermeden hemen önce CashPilotClub gezgine yeniden sorar ve önbelleğini atlar.
Birkaç dakika önce ulaşan bir ödeme uyarıyı hemen kaldırır ve satır bu daha yeni yanıtı
gösterir. Gezgin yanıt verirken yeni bir okuma gelirse CashPilotClub uyarıyı bir sonraki
kontrole kadar kaldırır. Sayfa gelenleri yenileyemezse, bir kontrol başarılı olana kadar
her uyarıyı kaldırır.

Hizmetle özel bir ödeme anlaşmanız varsa veya hizmet size Lightning üzerinden ödeme
yapıyorsa uyarı geçerli değildir: gezgin ikisini de görmez. Aksi halde, bir ödemenin
vadesi gelmiş göründüğü ve ulaşmadığı anlamına gelir. Hizmetin panosunu kontrol edin.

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
