---
source_hash: 52ef696e0271
---
# Perang naghihintay: mga paalala bago ka mawalan ng kita { #money-waiting-reminders-before-you-lose-earnings }

May mga provider na binabawi ang perang matagal nang nakatengga. Maaaring mag-expire ang isang balanse pagkatapos
ng ilang buwang walang aktibidad. Maaaring magsara ang palugit para mag-claim. Maaaring i-ban ng provider ang
isang account, tumigil sa pagbabayad o magsara habang nandoon pa ang iyong balanse.
Nababasa na ng CashPilotClub ang karamihan ng kailangan nito para makita ang mga ito bago mangyari. Ipinapakita ng panel na
**Money waiting** (Perang naghihintay) sa dashboard kung ano ang gagawin at hanggang kailan, at
nakakatanggap ang iyong mga notification channel ng push bago ang bawat deadline. Lumalabas din sa bell ng dashboard
ang paalalang may nakapirming petsa, gaya ng palugit para mag-claim.

Hindi kailanman nagki-claim o nagwi-withdraw ang CashPilotClub ng kahit ano para sa iyo. Nagli-link ang bawat paalala sa
sariling pahina ng provider, at doon ka kikilos. May dalawang eksepsyon, na parehong
para lang sa kung saan pinapayagan ito ng terms ng provider at parehong inilalarawan sa
[Mga pang-araw-araw na reward](daily-rewards.md): ang reward na kini-claim ng may-ari mula sa panel na Daily
rewards (Mga pang-araw-araw na reward), at ang reward na kusang kini-claim ng CashPilotClub pagkatapos i-on ng may-ari
ang auto-claim para sa serbisyong iyon.

## Ano ang ipinapaalala nito { #what-it-reminds-you-about }

**Mga patakaran mula sa sariling terms ng provider.** Bawat patakaran ay bumabanggit sa terms o
help page ng provider, at sa petsa kung kailan ito huling binasa ng isang tao. Binubuksan ito ng link na **Source** (Pinagmulan) sa
menu na **More** (Iba pa) ng row.

| Serbisyo | Paalala | Kailan |
|---|---|---|
| Grass | I-claim ang iyong Stage 2 USDC | Hanggang 21 Ene 2027: isinasara ng Grass ang pag-claim sa 22 Ene 2027 at itinatago nito ang hindi na-claim. |
| MystNodes | I-claim ang rewards ng nakaraang buwan | Sa loob ng 30 araw ng bawat buwanang distribusyon |
| Honeygain | I-withdraw ang iyong balanse | 24 na buwan pagkatapos itong unang umabot sa $20 |
| Honeygain | Panatilihing nagsi-share ang isang device, o mag-payout | 6 na buwan pagkatapos ng huling aktibidad o payout |
| Bitping | I-withdraw ang iyong balanse | 12 buwan pagkatapos ng huling withdrawal |
| Salad | Kumita ng ilang Reward Points, o gastusin ang iyong balanse | 12 buwan pagkatapos huling lumaki ang balanse. Hindi ito nire-reset ng paggastos ng bahagi nito. |

**Cash-out.** Sinasabi sa iyo ng CashPilotClub kapag umabot ang isang balanse sa minimum ng provider.
Angkop ito sa bawat serbisyong kinokolektahan nito, maliban sa mga serbisyong
kusang nagpa-payout. Dapat ding hindi bababa sa $5 ang halaga ng balanse, para ang provider
na may minimum na 5 sentimo ay hindi mangulit sa unang sentimo. Kapag mas mataas ang minimum ng provider,
ang minimum ng provider ang nasusunod. Kapag hindi ma-convert ng CashPilotClub ang minimum o ang balanse, wala itong
ipinapakita. Hindi ito kailanman nanghuhula na
maaari ka nang mag-withdraw.

**Pag-expire ng credential.** Nakakatanggap ka ng push bago mag-expire ang isang naka-save na token o cookie.
Ginagamit ng CashPilotClub ang petsa ng pag-expire na nakasaad mismo sa credential. Kapag wala itong
nakasaad, ginagamit ng CashPilotClub ang karaniwang tagal ng ganoong uri ng credential, binibilang
mula sa araw na sine-save mo ito. Nakikita na ito ng mga may-ari sa ilalim ng **Needs attention** (Kailangang asikasuhin),
na may button na **Renew** (I-renew), kaya hindi na ito inuulit ng panel. Ang mga may-ari lang ang nakakatanggap
ng mga paalala sa credential mula sa API, gaya ng credential health check.
Ang credential na tinanggihan ng provider ay nasa bell na at na-push na,
kaya hindi na ito muling nagpu-push.

**Ang iyong taunang income export.** Mula 1 hanggang 31 Enero, nakakatanggap ang mga may-ari ng paalala na i-download ang income export ng nakaraang taon sa kalendaryo kung may naitalang kita ang CashPilotClub para sa taong iyon.
Ipinapaliwanag ng [Income export para sa buwis](income-export.md#the-yearly-reminder) kung kailan ito ida-download.

## Aling mga serbisyo ang sakop nito { #which-services-it-covers }

Angkop ang paalala sa serbisyong ginagamit mo: isang naka-deploy, isang sine-set up mo
bilang external sa **Settings** (Mga setting) (ginagawa iyon ng pag-save ng mga credential nito), o isang app na iniuulat ng telepono. Ang serbisyong inalis mo
ay binibilang pa rin habang may hawak itong balanse, dahil nagsisimula ang mga orasan ng kawalan ng aktibidad
kapag huminto ito. Walang paalala ang mga custom na serbisyo at ang mga itinigil nang serbisyo.

## Sa bell { #in-the-bell }

Dalawang uri ng paalala ang ipinapakita ng bell:

- **Mga deadline.** Ang patakaran ng katalogo na may nakapirming petsa, gaya ng pag-claim sa Grass,
  ay lumalabas mula sa unang babala nito hanggang lumipas ang petsa. Nakikita ito ng lahat ng nakakakita ng
  dashboard. Ang **Done** (Tapos na) doon ay katulad ng **Done** (Tapos na) sa Money waiting:
  itinatago nito ang paalala para sa buong sambahayan. Ang Snooze at ang **Mute** (I-mute) sa Money
  waiting ay nagtatago rin nito sa bell.
- **Ang iyong income export.** Para sa mga may-ari lang, dahil ang mga may-ari lang ang makakapag-download ng
  export. Itinatago ito ng **Dismiss** (I-dismiss) hanggang sa susunod na Enero.

Sa Money waiting lang nananatili ang mga orasan ng aktibidad, ang mga buwanang palugit at ang cash-out. Iba-iba
ang mga ito sa bawat install at madalas bumalik, kaya mapupuno nila ang
bell.

## Mga petsa at "o mas maaga" { #dates-and-or-earlier }

Binibilang ng mga orasan ng aktibidad mula sa naitala ng CashPilotClub:

- ang huling pagkakataong lumaki ang balanse,
- ang huling payout,
- o ang unang reading na nasa minimum o higit pa.

Minsan nagsimula ang orasan bago ang unang reading ng CashPilotClub. Kung ganoon, maaaring mas maaga ang tunay na
deadline kaysa sa nakikita ng CashPilotClub, at sinasabi ng row na
"by 3 Oct 2027 or earlier" (hanggang 3 Okt 2027 o mas maaga).

Binubura ng CashPilotClub ang history ng kita pagkalipas ng 400 araw, at tumatakbo ang orasan ng Honeygain
nang 730 araw. Kaya iniimbak ng CashPilotClub ang bawat simula ng orasan sa unang pagkakataong
makita nito ito, at pinapanatili ito kahit wala na ang history sa likod nito. Nire-reset ng payout
ang orasan, maliban kung saan ang pagkita lang ang binibilang ng provider. Isa rito ang Salad: ang
payout na nag-iiwan ng balanse ay hindi nagre-reset sa 12 buwan nito.

Bihirang sabihin ng provider kung anong oras o sa aling timezone nagtatapos ang isang petsa. Kaya ang takdang araw ng
nakapirming petsa ay ang araw bago nito, at binibilang ng mga babala hanggang sa araw na iyon. Sa mismong
petsa, sinasabi ng paalala na huling araw na ito at maaaring sarado na ang palugit. Nawawala ito sa araw pagkatapos nito, dahil wala na ang pera.
Nananatili ang lumampas nang orasan at sinasabi nitong maaaring isinulat na ng provider bilang lugi ang
pera. Nananatili ito hanggang markahan mo itong tapos o i-mute ito, o hanggang i-reset ito ng isang payout.

## Ano ang magagawa mo sa isang paalala { #what-you-can-do-with-a-reminder }

Nakikita ng mga may-ari at editor ang mga button. Ang mga paalala lang ang nakikita ng mga viewer. Ang mga may-ari lang
ang makakakilos sa paalala sa credential.

- Itinatago ng **Done** (Tapos na), o **Requested** (Hiniling na) para sa withdrawal, ang paalalang ito. Bumabalik ang buwanang
  palugit sa susunod na buwan. Bumabalik nang isang beses ang withdrawal pagkalipas ng 14 na araw kung
  nandoon pa ang balanse, at nagtatanong kung dumating na ang payout. Pasok iyon
  sa 60 araw na palugit para sa dispute na ibinibigay ng karamihan ng provider.
- Itinatago ito ng **Snooze** (I-snooze) nang isang araw o isang linggo at pinipigil ang mga push nito. Hindi kailanman
  lumalampas ang snooze sa huling babala bago ang isang deadline.
- Ang **Mute** (I-mute), pagkatapos ang **This reminder** (Ang paalalang ito), ay nagmu-mute ng isang paalala. Ang **Mute** (I-mute), pagkatapos
  ang **All** (Lahat) at ang pangalan ng serbisyo, ay nagmu-mute ng bawat paalala ng serbisyong iyon. Isang
  halimbawa: ang Honeygain sa JumpTask mode, kung saan normal ang hindi gumagalaw na balanse. Nakalista ang mga naka-mute na
  paalala sa ibaba ng panel at sa **Settings** (Mga setting) >
  **Notifications** (Mga notification), bawat isa ay may **Unmute** (I-unmute).

Sa computer, nasa iisang linya sa ilalim ng paalala ang bawat aksyon. Sa telepono,
lumilipat sa **More** (Iba pa) ang **Snooze** (I-snooze) at ang **Mute** (I-mute). Sa ilalim ng paalala, may link na nagpapangalan
sa patakaran ng provider at sa site nito, halimbawa "Claim rules on
help.mystnodes.com, checked 24 Nov 2026" (Mga patakaran sa pag-claim sa help.mystnodes.com, sinuri noong 24 Nob 2026). Binubuksan nito ang sariling pahina ng provider
na may patakaran, at sinasabi ng petsa kung kailan namin ito huling sinuri.

Pinagsasaluhan ng buong sambahayan ang mga pagpiling ito. Kapag minarkahan ng isang tao na tapos ang isang paalala,
tapos na ito para sa lahat. Naitatala ang bawat pagpili sa audit log kasama ang pangalan ng
taong gumawa nito.

## Mga push { #pushes }

Napupunta ang mga paalala sa mga channel na itinakda mo para sa mga alerto: ntfy, isang webhook o Telegram
([configuration](configuration.md)). Kung walang channel na nakatakda, ang panel lang ang
lugar kung saan sila lumalabas.

- Isang push bawat babala, at isa sa takdang araw. Halimbawa, nagpu-push ang Grass 60,
  30, 7 at 1 araw bago ang 21 Ene 2027, ang huling ligtas na araw nito, pagkatapos sa 21 Ene, pagkatapos
  sa 22 Ene, ang mismong petsa, para sabihing maaaring sarado na ang pag-claim. Ang
  paalalang unang nakita 5 araw bago ang takdang araw nito ay nagpu-push nang isang beses, na may 5 araw na natitira.
- Naghihintay ang mga push sa pagtatapos ng quiet hours, na mula 21:00 hanggang 09:00 maliban kung
  babaguhin mo ang mga ito sa **Settings** (Mga setting) > **Notifications** (Mga notification)
  ([kung ano ang ginagawa ng bawat pagpili](configuration.md#notifications)). Ginagamit ng CashPilotClub ang
  timezone ng unang may-ari mula sa **Settings** (Mga setting), pagkatapos ang `TZ` ng container, pagkatapos ang UTC.
  Sa unang pagsusuri pagkatapos ng quiet hours, ipapadala ng CashPilotClub ang kasalukuyang babala kung aktibo pa ang paalala. Kung lumipas na ang petsa ng nakatakdang deadline bago matapos ang quiet hours, aalisin ng CashPilotClub ang paalala nang hindi ipinapadala ang nakabinbing push.
- Kapag higit sa 3 push ang sabay-sabay na dapat ipadala, isang buod ang matatanggap mo sa halip. Nangyayari ito
  sa araw na nag-upgrade ka, kapag sabay-sabay na lumalabas ang bawat balanseng lampas sa minimum nito.
- Dala ng push ang serbisyo, ang gagawin, ang mawawala sa iyo, ang petsa at ang
  link ng provider. Hindi ito kailanman nagdadala ng balanse, address, device id o
  pangalan ng worker. Maaaring pampubliko ang mga ntfy topic.
- May `kind: "obligation"` ang mga webhook payload, para mairuta ito ng Home Assistant at ng mga katulad na
  tool. May `kind: "reminder"` ang taunang paalala para sa income export.

## Para sa mga nag-aambag sa katalogo { #for-catalog-contributors }

Nakatira ang mga patakaran sa YAML file ng bawat serbisyo, sa ilalim ng `obligations:`.
Idinodokumento ng `services/_schema.yml` ang mga field. Magdagdag lang ng patakaran kapag
nakasaad ito sa sariling terms o docs ng provider, at kapag nakikita ng CashPilotClub ang signal na
pinagbabatayan nito. Dapat nasa sariling domain ng serbisyo ang link ng patakaran, dahil may mga pekeng
claim site para mismo sa mga serbisyong ito. Pumapalya ang CI sa isang invalid na patakaran, at
sa isang patakarang may petsa na lampas na nang higit sa 30 araw.
