---
source_hash: 4eb0eb15c543
---
# Soldes de paiement on-chain { #on-chain-payout-balances }

Ouvrez **Payouts** (Paiements) pour voir le solde d'une adresse de paiement publique. Bitcoin utilise
[mempool.space](https://mempool.space/docs/api/rest) et Kaspa utilise
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon et Solana utilisent
des nœuds RPC publics. CashPilotClub peut lire ces adresses sans clé.

| Ce que vous voyez | Ce que cela signifie |
|---|---|
| Un montant | L'explorateur a renvoyé un solde. Un zéro renvoyé s'affiche comme zéro. Survolez le montant pour voir la source. |
| **Pending** (En attente) | Sur Bitcoin, l'explorateur voit un changement non confirmé. Un plus signifie que des fonds arrivent. Un moins signifie que des fonds sont en train d'être dépensés. Le montant confirmé est affiché séparément. |
| **Could not check** (Vérification impossible) | L'explorateur n'a pas répondu ou a envoyé des données que CashPilotClub n'a pas pu lire. |
| **Address not valid** (Adresse non valide) | L'adresse n'a pas passé la vérification de format. CashPilotClub n'a pas envoyé la requête. |
| **Private chain** (Chaîne privée) | Lire un solde Monero nécessite votre clé de lecture privée (view key). Vérifiez le solde dans votre portefeuille. CashPilotClub ne vous demande jamais cette clé. |
| Un tiret | Il n'y a pas d'adresse ni de lecteur pour cette ligne, ou la consultation est désactivée. Quand un réglage désactive la consultation, survolez le tiret pour voir lequel. |

Le point d'accès public de Kaspa renvoie un seul solde. Il ne fournit pas de montant
en attente séparé.

La colonne on-chain affiche le solde actuel de l'adresse. Il peut inclure
des transferts venant d'autres sources. Le solde impayé du pool indique ce que le pool
détient encore pour vous. Un paiement OCEAN via Lightning n'apparaît pas dans le
solde on-chain. Le solde ne permet pas non plus de savoir quels transferts viennent de
votre pool.

## Ce qui est arrivé à l'adresse { #what-arrived-at-the-address }

Sous le solde, chaque ligne indique aussi si quelque chose est déjà arrivé à
l'adresse. Un solde faible ne prouve rien : c'est exactement ce que donne le fait de déplacer votre argent.
CashPilotClub lit donc plutôt les transferts entrants. Cela décrit l'adresse.
Dans un seul cas, la page va plus loin et indique qu'un paiement semble en retard (voir
ci-dessous).

| Ce que vous voyez | Ce que cela signifie |
|---|---|
| **Transfers have arrived** (Des transferts sont arrivés) | Au moins un transfert de valeur a atteint l'adresse. Cela n'indique ni qui l'a envoyé ni ce qu'il vaut. |
| **Nothing received yet** (Rien reçu pour l'instant) | L'explorateur a listé tout l'historique de l'adresse et rien n'est jamais arrivé. C'est normal avant qu'un service atteigne votre seuil de paiement, ou pour un service qui ne paie que sur demande. |
| **Receipts not checked** (Réceptions non vérifiées) | L'explorateur a échoué, l'historique dépasse une page, un paiement n'est pas encore confirmé, ou aucun explorateur ne peut répondre pour cette chaîne. Survolez pour voir pourquoi. |

Bitcoin répond sans clé. Ethereum et Polygon nécessitent votre propre
[clé d'API Etherscan](https://etherscan.io/apis) dans `CASHPILOT_ETHERSCAN_API_KEY`,
car les nœuds RPC publics ne peuvent pas lister les transferts. CashPilotClub ne fournit aucune clé partagée.
Etherscan voit alors quelles adresses vous vérifiez, reliées à votre compte.

Sur Ethereum et Polygon, CashPilotClub lit toutes les listes qu'Etherscan tient pour
l'adresse : transferts de jetons (ERC-20, ERC-721 et ERC-1155), transactions simples et internes,
récompenses de bloc et, sur Ethereum, récompenses d'oncle et retraits de
validateur. Un transfert de l'adresse vers elle-même ne compte pas. Un crédit
n'est listé par aucun explorateur : un contrat de jeton peut donner des jetons à une adresse pendant
la création du contrat, sans enregistrement de transfert. Aucun service ne paie de cette façon.

Kaspa n'affiche que **Transfers have arrived** (Des transferts sont arrivés), lorsque l'adresse détient un solde :
on ne peut pas compter sur son explorateur public pour lister l'historique complet d'une adresse.
Solana reste non vérifié : un paiement en jetons arrive sur un compte de jetons distinct que
l'historique propre de l'adresse ne liste pas.

Une variable `CASHPILOT_ONCHAIN_URL_<CHAIN>` vide désactive aussi cette vérification pour cette
chaîne.

### Quand un paiement semble en retard { #when-a-payout-looks-overdue }

Une ligne peut aussi indiquer **payout looks overdue** (paiement apparemment en retard). CashPilotClub ne l'affiche que lorsque
ces quatre conditions sont toutes remplies :

- Le service paie de lui-même dès que votre solde dépasse un minimum, et vous ne pouvez pas
  modifier ce minimum. Aujourd'hui, seul OCEAN est un tel service. Un pool où vous choisissez
  votre propre seuil n'affiche jamais cet avertissement : son solde peut rester au-dessus du
  minimum du catalogue sans que rien ne soit dû.
- Rien n'est jamais arrivé à l'adresse de paiement, et l'explorateur a listé tout son
  historique.
- Les lectures retenues couvrent au moins 7 jours calendaires UTC, mesurés de la date de la
  première lecture à celle de la lecture la plus récente. Le solde le plus bas
  que CashPilotClub a lu à chaque date était supérieur à ce minimum. Cela demande au moins
  8 lectures quotidiennes d'affilée. Un jour exactement au minimum ne
  compte pas. La lecture la plus récente doit dater d'aujourd'hui ou d'hier.
- Le solde a augmenté pendant ces jours. Un solde qui ne fait que rester au même niveau
  ne montre aucun nouveau gain, donc CashPilotClub ne peut pas savoir si un paiement est dû.

CashPilotClub compte à rebours à partir de la lecture la plus récente. Un jour sans lecture, une lecture
pour une autre adresse, une lecture dans une autre devise ou une baisse du solde
interrompt le décompte, et rien de ce qui précède ce point ne compte. Le solde ne fait qu'augmenter
jusqu'à ce que de l'argent parte, donc après une baisse la semaine recommence. Seules les lectures propres à ce serveur comptent :
les soldes importés depuis les workers ne comptent pas. Les lectures faites avant que CashPilotClub n'enregistre
l'adresse et le solde le plus bas du jour ne comptent pas non plus, donc l'avertissement
ne peut apparaître qu'après une semaine de nouvelles lectures. Il en va de même si vous faites tourner une
version plus ancienne de CashPilotClub sur les mêmes données puis que vous remettez à jour : l'ancienne version ne
conserve pas ces enregistrements, donc CashPilotClub les oublie et recommence la semaine.

Juste avant d'afficher l'avertissement, CashPilotClub interroge à nouveau l'explorateur en contournant
son cache. Un paiement arrivé il y a quelques minutes retire l'avertissement immédiatement,
et la ligne affiche cette réponse plus récente. Si une nouvelle lecture arrive pendant que l'explorateur
répond, CashPilotClub retire l'avertissement jusqu'à la prochaine vérification. Si la page ne peut pas
actualiser les réceptions, elle retire tout avertissement jusqu'à ce qu'une vérification réussisse.

L'avertissement ne s'applique pas si vous avez un accord de paiement personnalisé avec le
service, ou s'il vous paie via Lightning : l'explorateur ne voit ni l'un ni l'autre. Sinon,
il signifie qu'un paiement semble dû et n'est pas arrivé. Vérifiez le tableau de bord du service.

## Choisir où part la consultation { #choose-where-the-lookup-goes }

Chaque consultation transmet à l'explorateur votre adresse de paiement publique et l'IP du serveur de l'interface.
L'explorateur peut relier les adresses que vous vérifiez depuis la même IP.

Définissez l'URL de base dans l'environnement du conteneur de l'interface si vous faites tourner votre propre nœud.
Ne définissez pas la variable pour utiliser la valeur par défaut. Donnez-lui une valeur vide pour désactiver
la consultation pour cette chaîne.

Par exemple, un fichier d'override Compose pour le service de l'interface pourrait contenir :

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Utilisez l'URL de base de l'API Esplora ou Kaspa pour configurer Bitcoin ou Kaspa.
Le point d'accès Bitcoin fournit aussi la difficulté du réseau et les récompenses de bloc pour les
[gains attendus](fleet.md#running-costs) d'un pool Bitcoin. Cette lecture nécessite un
backend mempool (son API `/v1/mining`) ; un simple serveur Esplora ne répond qu'à la
consultation du solde, et la ligne du pool n'affiche alors aucun montant attendu.
Pour Ethereum, Polygon et Solana, définissez les variables correspondantes
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` ou
`CASHPILOT_ONCHAIN_URL_SOLANA` sur l'URL RPC d'un nœud. Utilisez une URL HTTP ou HTTPS
sans identifiants, sans chaîne de requête et sans fragment. Appliquez le changement en
recréant le conteneur de l'interface avec le nouvel environnement.
