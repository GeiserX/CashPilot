---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

URnetwork est un réseau décentralisé de VPN et de partage de bande passante. Vous gagnez de l’argent en fournissant de la bande passante en tant que fournisseur communautaire. Le conteneur du fournisseur s’authentifie avec l’e-mail et le mot de passe de votre compte (la sous-commande `auth-provide` du binaire), stocke le JWT de session dans le volume `urnetwork-data` et commence à fournir de la bande passante, sans extraction manuelle de jeton.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Retrait minimum | Non précisé |
| Fréquence des paiements | Par époque (hebdomadaire), sur réclamation |
| Moyens de paiement | Crypto (SN25α sur Bittensor) |

> Fonctionne sur VPS et connexion résidentielle. Paiement en SN25α (sous-réseau 25 de Bittensor) par époque hebdomadaire depuis le 06/10/2026. Prend en charge le mode proxy pour les configurations à plusieurs IP.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Non |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Linux, Android |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir vos identifiants { #2-get-your-credentials }

Le fournisseur se connecte avec l’e-mail et le mot de passe de votre compte URnetwork. Vous n’avez pas de compte ? Inscrivez-vous avec [URnetwork](https://ur.io/c?bonus=1Q3G19). Si vous avez créé le compte avec une connexion Google ou Apple, définissez d’abord un mot de passe : le fournisseur sans interface graphique n’a pas de navigateur dans lequel exécuter un flux SSO.

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilotclub }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **URnetwork**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Saisissez votre e-mail et votre mot de passe, puis cliquez sur **Deploy URnetwork** (Déployer URnetwork). Le fournisseur s’authentifie au premier démarrage (`Jwt written to /root/.urnetwork/jwt` dans son journal), conserve la session dans le volume `urnetwork-data` et commence à fournir de la bande passante.

### 4. Recevoir vos paiements { #4-get-paid }

URnetwork paie les fournisseurs en SN25α, le jeton du sous-réseau 25 de Bittensor. Les crédits du règlement v2 s’accumulent sans expiration.

1. Connectez-vous à votre compte URnetwork et ouvrez **Earnings** (Gains). Le portail d’abonnement gère les paiements des abonnements.
2. Associez votre coldkey Bittensor et donnez votre consentement au paiement.
3. Attendez un paiement automatique ou utilisez **Claim now** (Réclamer maintenant) lorsque la page indique que vous y êtes admissible. URnetwork prend en charge les frais de réseau dans les deux cas.

Pour réclamer directement, utilisez une clé de gaz EVM approvisionnée en TAO. Les SN25α sont versés sur votre coldkey. [API de règlement URnetwork](https://ur.io/docs/api/other)

> **Vous avez déjà déployé URnetwork et il n’a jamais rien rapporté ?** Les versions de CashPilotClub antérieures à ce correctif demandaient une variable `UR_AUTH_TOKEN` que le binaire du fournisseur n’a jamais lue, si bien que le conteneur fonctionnait simplement sans authentification (problème n° 344). Mettez CashPilotClub à jour, puis redéployez URnetwork avec **Deploy** (Déployer) depuis le catalogue, en utilisant votre e-mail et votre mot de passe.

## Application Android { #android-app }

L’application Android URnetwork démarre comme un client VPN, avec **Provide mode** (Mode de partage) réglé sur **Never** (Jamais). L’installer et vous y connecter ne partage rien et ne rapporte rien tant que vous n’activez pas le partage :

1. Ouvrez **Account > Settings > Provide mode** (Compte > Paramètres > Mode de partage) et choisissez **Always** (Toujours). (**Auto** (Automatique) ne partage publiquement que lorsque votre propre VPN est connecté ; **Network** (Réseau) ne partage qu’avec vos propres appareils.) Juste en dessous, laissez **Allow providing on cellular network** (Autoriser le partage sur le réseau cellulaire) désactivé, sauf si vous voulez consommer des données mobiles.
2. Sous **Settings > General** (Paramètres > Général), activez **Ignore battery optimizations** (Ignorer les optimisations de la batterie) pour qu’Android n’interrompe pas le partage en arrière-plan.
3. Ouvrez **Earnings** (Gains) et associez un portefeuille Bittensor afin que les paiements puissent être envoyés.

Activer Provide mode fait passer le trafic d’autres personnes par votre connexion.

## Configuration Docker { #docker-configuration }

- **Image :** `bringyour/community-provider:g4-latest` (le canal de publication que la [documentation du fournisseur](https://docs.ur.io/provider) désigne comme le plus stable)
- **Plateformes :** linux/amd64, linux/arm64

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Oui | Non | L’e-mail de votre compte URnetwork |
| `UR_PASSWORD` | Password | Oui | Oui | Le mot de passe de votre compte URnetwork (sans espaces) ; utilisé par `auth-provide`, la session persiste dans le volume |
