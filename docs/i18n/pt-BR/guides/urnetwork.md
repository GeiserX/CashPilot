---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

A URnetwork é uma rede descentralizada de VPN e compartilhamento de largura de banda. Você ganha ao fornecer largura de banda como provedor da comunidade. O contêiner do provedor se autentica com o e-mail e a senha da sua conta (o subcomando `auth-provide` do binário), armazena o JWT da sessão no volume `urnetwork-data` e começa a fornecer, sem nenhuma extração manual de token.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $5 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | Não informado |
| Frequência de pagamento | Por época (semanal), mediante reivindicação |
| Métodos de pagamento | Cripto (SN25α na Bittensor) |

> Funciona em VPS e conexões residenciais. Pago em SN25α (subnet 25 da Bittensor) por época semanal desde 06/10/2026. Oferece suporte ao modo proxy para configurações com vários IPs.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Não |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Linux |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se na [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha suas credenciais { #2-get-your-credentials }

O provedor entra com sua conta normal da URnetwork: o e-mail e a senha que você usa em [ur.io](https://ur.io). Precisa de uma conta? Cadastre-se pelo [ur.io](https://ur.io/c?bonus=1Q3G19). Se você criou a conta com login do Google ou da Apple, defina uma senha nela primeiro: o provedor headless não tem um navegador para executar um fluxo de SSO.

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha da **URnetwork**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-a ali. Informe seu e-mail e sua senha e clique em **Deploy URnetwork** (Implantar URnetwork). O provedor se autentica na primeira inicialização (`Jwt written to /root/.urnetwork/jwt` no log), mantém a sessão no volume `urnetwork-data` e começa a fornecer.

### 4. Receba o pagamento { #4-get-paid }

A URnetwork paga os provedores em SN25α, o token da subnet 25 da Bittensor. Os créditos de liquidação v2 se acumulam sem expirar.

1. Entre em [ur.io/app/account/earnings](https://ur.io/app/account/earnings). O portal pay.ur.io é para assinaturas, não para pagamentos.
2. Vincule sua coldkey da Bittensor e dê consentimento para o pagamento.
3. Aguarde um pagamento automático ou use **Claim now** (Reivindicar agora) quando a página mostrar que você está apto. A URnetwork cobre a taxa de rede nas duas opções.

Para reivindicar diretamente, use uma chave de gas EVM com saldo em TAO. O SN25α vai para sua coldkey. [API de liquidação da URnetwork](https://ur.io/docs/api/other)

> **Implantou a URnetwork antes e ela nunca rendeu nada?** As versões do CashPilotClub anteriores a esta correção pediam uma variável `UR_AUTH_TOKEN` que o binário do provedor nunca leu, então o contêiner simplesmente rodava sem autenticação (problema nº 344). Atualize o CashPilotClub e depois clique em **Deploy** (Implantar) na URnetwork novamente pelo catálogo, com seu e-mail e sua senha.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `bringyour/community-provider:g4-latest` (o canal de versões que a [documentação do provedor](https://docs.ur.io/provider) indica como o mais estável)
- **Plataformas:** linux/amd64, linux/arm64

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Sim | Não | O e-mail da sua conta URnetwork (login no ur.io) |
| `UR_PASSWORD` | Password | Sim | Sim | A senha da sua conta URnetwork (sem espaços); usada pelo `auth-provide`, a sessão persiste no volume |
