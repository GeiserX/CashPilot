---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

Traffmonetizer vous permet de monétiser votre trafic internet en partageant votre bande passante avec des entreprises vérifiées. Ses [conditions](https://traffmonetizer.io/terms-of-service) n’autorisent que les IP résidentielles et interdisent les serveurs, VPN et proxys : ce service n’a donc pas sa place sur un VPS. Il utilise une authentification simple par jeton, transmise par des arguments de ligne de commande. Il prend en charge les architectures ARM pour le Raspberry Pi et les appareils similaires.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Retrait minimum | 10 $ |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | Crypto, banque |

> Les emplacements aux États-Unis et en Europe rapportent davantage. Chaque connexion domestique sur laquelle vous l’exécutez ajoute sa propre IP résidentielle. Les conditions interdisent les VPN et les proxys : un proxy n’est donc pas un moyen d’ajouter des IP.

> **Une même IP publique partage le trafic.** Lorsque plusieurs appareils utilisent la même IP résidentielle, Traffmonetizer répartit le trafic entre eux. Ajouter des appareils sur cette connexion n’augmente pas les gains totaux.

## Retirer ses gains { #cashing-out }

Minimum de 10 $. PayPal n’est plus proposé. Enregistrez d’abord un moyen de retrait dans le profil : USDT sur Solana ou TON (frais les plus bas), Arbitrum (frais faibles) ou Tron TRC20 (frais de réseau élevés), ou bien un virement bancaire à partir de 1 000 $. La première adresse enregistrée s’applique immédiatement ; toute modification ultérieure nécessite une confirmation par e-mail. Le tableau de bord peut demander un contact de messagerie (WhatsApp, Telegram ou Skype) avant le premier retrait. Chaque demande ne porte que sur des dollars entiers et les centimes restent sur le solde.

## Changement de domaine (novembre 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Le 2 novembre 2026, l’ancien domaine a cessé de répondre : le bureau d’enregistrement a suspendu le domaine. Traffmonetizer a transféré le site web, le tableau de bord et l’API vers un nouveau domaine, l’a annoncé par e-mail le 3 novembre et a publié une nouvelle image `traffmonetizer/cli_v2` le jour même. Les conteneurs qui utilisent l’ancienne image continuent d’afficher `Status: [any ip] - disconnected` dans leurs journaux et ne rapportent rien.

Si vous exécutiez Traffmonetizer avant la migration :

1. **Supprimez le conteneur des VPS et des serveurs.** N’exécutez pas Traffmonetizer sur un VPS ou un serveur. S’il y tourne déjà, supprimez le conteneur dans CashPilotClub.
2. **Redéployez uniquement sur des workers à IP résidentielle.** Sur chaque worker doté d’une IP résidentielle, ouvrez la ligne Traffmonetizer dans CashPilotClub et redéployez sans rien modifier. Le déploiement récupère la nouvelle image et conserve votre jeton et le nom de l’appareil. `docker logs cashpilot-traffmonetizer` devrait alors afficher `connected`. Votre jeton actuel continue de fonctionner pour le conteneur.
3. **Remplacez le jeton du collecteur de gains s’il est rejeté.** Le jeton que nous avions copié depuis l’ancien tableau de bord recevait `401 Unauthorized` de la nouvelle API, tandis qu’un nouveau jeton obtenu sur le nouveau tableau de bord a fonctionné immédiatement. Si CashPilotClub signale que votre jeton Traffmonetizer est rejeté, connectez-vous à votre tableau de bord Traffmonetizer, copiez `authToken` comme à l’étape 2 de la configuration, puis collez-le sous **Settings → Earnings collection** (Paramètres → Collecte des gains).

Le compte, le solde et les appareils ont été transférés sans changement. Les liens de parrainage de l’ancien domaine ont cessé de fonctionner. Si vous partagez votre propre lien de parrainage Traffmonetizer, gardez votre partie `?aff=<your code>` et changez seulement le domaine pour le domaine actuel, celui du lien d’inscription ci-dessous.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Oui (les conditions interdisent les serveurs, VPN et proxys) |
| Appareils par IP | Illimité |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Android |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir vos identifiants { #2-get-your-credentials }

Connectez-vous à votre tableau de bord Traffmonetizer, appuyez sur F12, ouvrez **Application → Local Storage → l’entrée du tableau de bord Traffmonetizer** et copiez la valeur `authToken`. Le collecteur de gains de CashPilotClub utilise le même jeton, sous **Settings → Earnings collection** (Paramètres → Collecte des gains).

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilotclub }

Choisissez un worker doté d’une IP résidentielle. Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **Traffmonetizer**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Collez votre jeton, puis cliquez sur **Deploy Traffmonetizer** (Déployer Traffmonetizer).

## Configuration Docker { #docker-configuration }

- **Image :** `traffmonetizer/cli_v2`
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub étiquette chaque tag de cette image `linux/amd64`, y compris les véritables compilations ARM, donc Docker ne peut pas les choisir lui-même. CashPilotClub déploie `arm64v8` sur un worker ARM 64 bits et `arm32v7` sur un worker ARM 32 bits, d’après l’architecture signalée par le worker. Pour une exécution manuelle sur un Raspberry Pi, utilisez explicitement le tag `arm64v8` (ou `arm32v7`).

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Oui | Oui | La valeur `authToken` dans le Local Storage de votre navigateur sur le tableau de bord actuel |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Non | Non | Nom affiché dans le tableau de bord pour la gestion de l’appareil (par défaut : `cashpilot-{hostname}`) |
| `HOME` | Data folder | Non | Non | Où l’agent conserve son identifiant d’appareil, dans le volume de données. Laissez-le tel quel (par défaut : `/var/lib/tm`) |

### Identifiant de l’appareil { #device-id }

L’agent conserve son identifiant d’appareil dans `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub définit `HOME=/var/lib/tm` et y monte le volume `traffmonetizer-data`, comme le fait la [page Docker Hub](https://hub.docker.com/r/traffmonetizer/cli_v2) de Traffmonetizer elle-même : l’appareil garde donc son identifiant lors des mises à jour d’image et des redéploiements. Chaque copie supplémentaire sur un worker reçoit son propre volume (`traffmonetizer-data-2`, `-3`, ...) et son propre identifiant d’appareil. Supprimer une copie supprime son volume.

Les copies déployées avant l’existence du volume gardaient l’identifiant dans le conteneur lui-même, si bien que chaque mise à jour enregistrait un nouvel appareil. Le premier redéploiement après la mise à niveau crée les volumes, et chaque copie s’enregistre une fois comme nouvel appareil. Ensuite, elle garde son identifiant. Supprimez les anciens appareils hors ligne dans le tableau de bord Traffmonetizer si vous voulez une liste propre.
