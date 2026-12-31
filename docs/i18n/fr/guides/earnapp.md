---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

!!! danger "EarnApp interdit la façon dont CashPilotClub l’exécute : lisez ceci d’abord"

    Le centre d’aide d’EarnApp indique : **« Installing EarnApp on Virtual Machines
    (VMs), Docker containers, or hosting services is strictly prohibited. »** (L’installation
    d’EarnApp sur des machines virtuelles (VM), dans des conteneurs Docker ou sur des services
    d’hébergement est strictement interdite.) Il cite les **serveurs personnels ou domestiques**
    et **« any device used for business or monetization purposes »** (tout appareil utilisé à des
    fins commerciales ou de monétisation) comme environnements interdits, et précise que la sanction
    est la **résiliation de votre compte sans préavis** et l’**annulation de tout paiement en attente**.

    CashPilotClub déploie chaque service sous forme de conteneur Docker, généralement sur un serveur
    domestique. **Déployer EarnApp avec CashPilotClub signifie que vous acceptez sciemment ce
    risque.** Ce guide est conservé pour que votre décision soit éclairée, et non pour dissimuler
    ce risque derrière un lien d’inscription.

    EarnApp prend en charge les ordinateurs de bureau, portables, téléphones et Raspberry Pi ordinaires
    au moyen de son propre programme d’installation. Si vous voulez gagner de l’argent avec lui, c’est
    la voie qui ne met pas votre compte et votre solde en danger, et CashPilotClub ne peut pas la gérer.

## Description { #description }

EarnApp, de Bright Data, vous permet de vendre votre bande passante inutilisée pour gagner un revenu passif. Bright Data est le plus grand réseau de proxys au monde et permet la collecte de données pour des entreprises du Fortune 500.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Retrait minimum | 10 $ |
| Fréquence des paiements | Sur demande (retrait automatique disponible : PayPal 10 $ min., Wise 10 $ min., Amazon 50 $ min.) |
| Moyens de paiement | PayPal, carte cadeau Amazon, Wise |

> Dépend fortement du lieu. Les IP américaines et européennes sont les plus rémunératrices. Les gains augmentent avec la bande passante consommée.

## Retirer ses gains { #cashing-out }

Activez une fois la retrait automatique et EarnApp effectue lui-même les paiements chaque fois que le solde atteint le minimum du moyen choisi : 10 $ pour PayPal, 10 $ pour Wise et 50 $ pour Amazon. Les paiements PayPal proviennent de Bright Data Ltd. En octobre 2026, un paiement PayPal est arrivé avec un montant inférieur d’environ 2 % au solde retiré.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Oui |
| Appareils par compte | 15 |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Linux, Android |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Créer un UUID de nœud { #2-make-a-node-uuid }

Chaque appareil a besoin de son propre UUID : `sdk-node-` suivi de 32 caractères hexadécimaux minuscules. Créez-en un avec :

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Utilisez un nouvel UUID sur chaque machine. Deux conteneurs ayant le même UUID comptent pour un seul appareil.

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilotclub }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **EarnApp**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Collez l’UUID dans **Node UUID** (UUID du nœud), puis cliquez sur **Deploy EarnApp** (Déployer EarnApp).

### 4. Associer l’appareil à votre compte { #4-link-the-device-to-your-account }

Cette étape est facile à oublier, et elle vous coûte de l’argent si vous l’oubliez. Un nœud qui n’est jamais associé
continue de fonctionner et de transporter du trafic, mais EarnApp crédite ses gains à l’appareil, et non à
vous. Votre solde ne bouge pas, ce qui donne l’impression que le nœud ne rapporte rien.

Après le déploiement, CashPilotClub affiche le lien de l’appareil dans le résultat du déploiement.
Vous le trouvez aussi dans le journal du conteneur (`docker logs cashpilot-earnapp`).
Une copie derrière un proxy a son propre UUID et tourne sous le nom `cashpilot-earnapp-p<proxy id>` ; son
lien se trouve donc dans le journal de ce conteneur (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker conserve chaque journal depuis le démarrage du conteneur, donc le lien y reste
après la disparition du résultat du déploiement.
Ouvrez le lien une fois pour chaque appareil en étant connecté à EarnApp. La page devrait
afficher « Device successfully linked » (Appareil associé avec succès).

Pour vérifier, ouvrez **Passive income** (Revenu passif) dans le tableau de bord d’EarnApp. Chaque appareil que vous exécutez devrait figurer
dans la liste. S’il en manque un, il n’est pas encore associé. Vous pouvez l’associer plus tard sans problème : les gains obtenus
pendant qu’il n’était pas associé sont transférés sur votre solde au moment de l’association. L’un de nos propres nœuds a fonctionné sans association pendant
95 jours, et son association a ajouté d’un coup les gains de toute cette période.

Renouvelez l’association chaque fois que vous redéployez avec un nouvel UUID. Un redéploiement qui conserve l’UUID ne nécessite aucune action.

## Configuration Docker { #docker-configuration }

- **Image :** `drumsergio/cashpilot-earnapp:1.665.73-r5`, l’image propre à CashPilotClub
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7

L’image ne contient aucun code de Bright Data. Au premier démarrage, elle télécharge la compilation épinglée d’EarnApp
depuis le CDN de Bright Data, vérifie son sha256 et la met en cache dans le volume `earnapp-data`. Le
premier démarrage nécessite donc que ce CDN soit accessible. `EARNAPP_UUID` doit être `sdk-node-` suivi de 32
caractères hexadécimaux minuscules, comme l’affiche `earnapp showid`. Si `earnapp run` se termine, l’image
le redémarre dans le même conteneur et l’indique dans le journal : le conteneur lui-même
continue de fonctionner. EarnApp ne restitue jamais la mémoire et sa consommation augmente avec son trafic, donc l’image
redémarre également `earnapp run` dès qu’il utilise les trois quarts de la limite de mémoire du conteneur : 192 Mo
pour la limite de 256 Mo définie par CashPilotClub. Un appareil migré depuis `fazalfarhan01/earnapp:lite` conserve son
UUID et son volume.

Il existe une exception à l’épinglage : le CDN de Bright Data ne conserve que la compilation actuellement fournie par son programme d’installation.
Si la compilation épinglée a disparu et que le volume ne contient aucune copie en cache, l’image exécute à la place la compilation
indiquée par le programme d’installation, vérifiée uniquement par rapport au fichier `.sha256` non signé du CDN lui-même, et consigne
ce choix à chaque démarrage. Une copie en cache de la compilation épinglée est vérifiée par rapport à l’épinglage à chaque démarrage. Consultez la section Upgrades de
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Si vous avez besoin d’une autre image, indiquez-la dans la zone **Advanced** (Avancé) du formulaire de déploiement. Pour `venatum/earnapp`,
seul le tag `lite` fonctionne : `venatum/earnapp` (`latest`) et `venatum/earnapp:debian` démarrent
systemd et nécessitent un conteneur privilégié, donc CashPilotClub les refuse, comme il refuse toute image
qui démarre un système d’initialisation.

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Oui | Non | L’identifiant de votre nœud EarnApp : sdk-node- suivi de 32 caractères hexadécimaux minuscules, tel que 'earnapp showid' l’affiche |
