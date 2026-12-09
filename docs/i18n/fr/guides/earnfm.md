---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

Earn.fm vous paie pour partager votre bande passante internet. L’authentification s’effectue au moyen d’une clé API UUID obtenue sur le tableau de bord. Image Docker légère et déploiement simple.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Fourchette mensuelle | 0 à 3 $ (estimation) |
| Par | appareil |
| Retrait minimum | 15 $ |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | Crypto, PayPal, carte cadeau, banque |

> Plateforme relativement récente. Les gains varient selon le lieu et la bande passante disponible.

## Retirer ses gains { #cashing-out }

Minimum de 15 $. Moyens disponibles : USDT sur BEP20 ou Polygon (1 $ de frais) ou TRC20 (3 $ de frais), PayPal, cartes cadeaux Amazon ou Starbucks à partir de 15 $, ou virement bancaire à partir de 1 000 $ avec déduction des frais de transfert. Avant le premier retrait, vous remplissez un profil de facturation (nom légal et adresse), utilisé pour les reçus de paiement.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Préférée ; VPS et centre de données autorisés |
| Appareils par IP | 1 |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Linux |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir votre clé API { #2-get-your-api-key }

Après votre inscription, accédez à [app.earn.fm](https://app.earn.fm) > Account Settings (Paramètres du compte) et copiez votre clé API UUID.

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilot }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **Earn.fm**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Collez votre clé API et cliquez sur **Deploy Earn.fm** (Déployer Earn.fm).

La clé API ne sert qu’à exécuter le client. Pour voir votre solde sur le tableau de bord de CashPilotClub, ajoutez l’e-mail et le mot de passe de votre compte Earn.fm sous **Settings → Earnings collection** (Paramètres → Collecte des gains).

## Opérateurs de parc (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm propose également un niveau fournisseur appelé **Fleetshare** pour les parcs plus importants. Fleetshare n’est pas répertorié comme service dans le catalogue de CashPilotClub : il nécessite une validation manuelle par l’équipe, une procédure KYC en ligne et un contrat de fournisseur signé. De plus, son image de conteneur utilise le réseau de l’hôte et récupère Watchtower, ce qui entre en conflit avec les réglages par défaut d’isolement réseau et d’images épinglées de CashPilotClub. Consultez les [prérequis de Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) si vous exploitez directement un parc admissible.

## Configuration Docker { #docker-configuration }

- **Image :** `earnfm/earnfm-client`
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Oui | Oui | Clé API UUID depuis app.earn.fm > Account Settings |
