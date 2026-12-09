---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

Repocket vous permet de gagner un revenu passif en partageant votre bande passante internet inutilisée. Les IP résidentielles sont les plus rémunératrices ; les IP de VPS ou de centre de données sont acceptées à des taux inférieurs. Le conteneur Docker s’authentifie avec l’e-mail de votre compte et une clé API obtenue sur le tableau de bord de Repocket (pas avec votre mot de passe).

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Fourchette mensuelle | 0 à 4 $ (estimation) |
| Par | appareil |
| Retrait minimum | 4 $ (2 $ après le premier retrait) |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | Carte cadeau (Tremendous), crypto (USDT sur Polygon) |

> Les IP résidentielles rapportent davantage. Les IP de VPS ou de centre de données sont acceptées, mais à des taux inférieurs.

## Retirer ses gains { #cashing-out }

Repocket définit le minimum pour chaque compte : 4 $ avant le premier retrait et 2 $ ensuite en octobre 2026, bien en deçà des 20 $ annoncés auparavant. Moyens disponibles : Tremendous (à votre adresse e-mail) ou USDT sur Polygon. Chaque demande est confirmée depuis un lien reçu par e-mail dans un délai de deux heures, et une seule demande peut être en attente à la fois. En octobre 2026, Repocket a refusé une demande Tremendous avec le message « Please, message support », tandis qu’un retrait en USDT sur Polygon a abouti.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Oui |
| Appareils par compte | Repocket peut imposer des limites. Ses conditions ne fixent aucun plafond précis. |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Linux, Android |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [Repocket](https://link.repocket.com/b1zM).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir votre clé API { #2-get-your-api-key }

Connectez-vous et ouvrez [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Partage de bande passante). Copiez la **API key** (clé API) affichée sous **Use this API key with Docker** (Utilisez cette clé API avec Docker). C’est cette clé API, et non le mot de passe de votre compte, que le conteneur Docker utilise pour s’authentifier.

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilot }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **Repocket**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Saisissez l’e-mail de votre compte et la clé API, puis cliquez sur **Deploy Repocket** (Déployer Repocket). La clé est un UUID de version 4 : huit caractères hexadécimaux, puis trois groupes de quatre caractères, puis douze, séparés par des traits d’union. CashPilotClub refuse toute autre valeur avant de contacter le worker, si bien qu’un mot de passe collé par erreur n’atteint jamais le conteneur. Le collecteur de gains sous **Settings → Earnings collection** (Paramètres → Collecte des gains) utilise une connexion distincte avec l’e-mail et le mot de passe de votre compte ; il ne configure pas le conteneur.

### Récupérer un conteneur qui redémarre en boucle { #recover-a-container-that-keeps-restarting }

Un conteneur Repocket démarré avec un mot de passe, ou toute autre valeur incorrecte, dans `RP_API_KEY` consigne une erreur 403 `Access denined.` (cette orthographe est celle de Repocket), se termine, puis Docker le redémarre. Changer l’image de CashPilotClub ou redémarrer le conteneur ne modifie pas son environnement ; la seule solution est donc de créer un nouveau conteneur :

1. Ouvrez Repocket sur le tableau de bord et cliquez sur **Remove** (Supprimer). Rien n’est perdu : Repocket conserve votre solde et vos appareils de son côté.
2. Redéployez Repocket et saisissez la clé API de la [page Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). CashPilotClub rejette désormais l’ancienne valeur enregistrée, donc un redéploiement ne peut pas la réintroduire.
3. Vérifiez les journaux et le nombre de redémarrages du conteneur après une minute pour confirmer qu’il se connecte.

## Configuration Docker { #docker-configuration }

- **Image :** `repocket/repocket`
- **Plateformes :** linux/amd64, linux/arm64

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Oui | Non | L’e-mail de votre compte Repocket |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Oui | Oui | Votre clé API Repocket, obtenue sur la page Bandwidth sharing du tableau de bord (et non le mot de passe de votre compte) |
