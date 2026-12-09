---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O Traffmonetizer permite monetizar o seu tráfego de internet compartilhando largura de banda com empresas verificadas. Seus [termos](https://traffmonetizer.io/terms-of-service) permitem apenas IP residencial e proíbem servidores, VPNs e proxies, portanto ele não deve ser usado em uma VPS. Usa uma autenticação simples por token, passada por argumentos de linha de comando. Oferece suporte a arquiteturas ARM para Raspberry Pi e dispositivos semelhantes.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $4 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | $10 |
| Frequência de pagamento | Sob solicitação |
| Métodos de pagamento | Cripto, banco |

> Localizações nos EUA e na UE rendem mais. Cada conexão doméstica em que você o executa adiciona o próprio IP residencial. Os termos proíbem VPNs e proxies, portanto um proxy não é uma forma de adicionar IPs.

> **Um IP público compartilha o tráfego.** Quando vários dispositivos usam o mesmo IP residencial, o Traffmonetizer divide o tráfego entre eles. Adicionar dispositivos nessa conexão não aumenta os ganhos totais.

## Saques { #cashing-out }

Mínimo de $10. O PayPal não é mais oferecido. Primeiro, salve um método de pagamento no perfil: USDT na Solana ou TON (taxas mais baixas), Arbitrum (taxas baixas) ou Tron TRC20 (taxas de rede altas), ou uma transferência bancária a partir de $1.000. O primeiro endereço salvo é aplicado imediatamente; alterá-lo depois exige confirmação por e-mail. O painel pode pedir um contato de mensageiro (WhatsApp, Telegram ou Skype) antes do primeiro saque. Uma solicitação paga dólares inteiros, e os centavos permanecem no saldo.

## Migração de domínio para traffmonetizer.io (novembro de 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Em 2 de novembro de 2026, traffmonetizer.com parou de resolver: o registrador suspendeu o domínio. O Traffmonetizer migrou o site, o painel e a API para traffmonetizer.io, anunciou a mudança por e-mail em 3 de novembro e publicou uma nova imagem `traffmonetizer/cli_v2` no mesmo dia. Contêineres na imagem antiga continuam registrando `Status: [any ip] - disconnected` e não rendem nada.

Se você executava o Traffmonetizer antes da migração:

1. **Remova o contêiner de VPSs e servidores.** Não execute o Traffmonetizer em uma VPS ou servidor. Se ele já estiver rodando lá, remova o contêiner no CashPilotClub.
2. **Reimplante somente em workers com IP residencial.** Em cada worker com IP residencial, abra a linha do Traffmonetizer no CashPilotClub e implante novamente sem mudar nada. A implantação baixa a nova imagem e mantém o seu token e o nome do dispositivo. Depois disso, `docker logs cashpilot-traffmonetizer` deve mostrar `connected`. Seu token atual continua funcionando no contêiner.
3. **Substitua o token do coletor de ganhos se ele for recusado.** O token que havíamos copiado de app.traffmonetizer.com recebeu `401 Unauthorized` da nova API, e um token novo obtido no novo painel funcionou imediatamente. Se o CashPilotClub informar que seu token do Traffmonetizer foi recusado, entre em [app.traffmonetizer.io](https://app.traffmonetizer.io), copie `authToken` como no passo 2 da configuração e cole-o em **Settings → Earnings collection** (Configurações → Coleta de ganhos).

A conta, o saldo e os dispositivos foram transferidos sem alterações. Seus links de indicação antigos param de funcionar com o domínio antigo; `https://traffmonetizer.io/?aff=<your code>` funciona da mesma forma.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sim (os termos proíbem servidores, VPNs e proxies) |
| Dispositivos por IP | Ilimitados |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Android |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha suas credenciais { #2-get-your-credentials }

Entre em [app.traffmonetizer.io](https://app.traffmonetizer.io), pressione F12, abra **Application → Local Storage → https://app.traffmonetizer.io** e copie o valor de `authToken`. O coletor de ganhos do CashPilotClub usa o mesmo token, em **Settings → Earnings collection** (Configurações → Coleta de ganhos).

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Escolha um worker com IP residencial. Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **Traffmonetizer**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Cole seu token e clique em **Deploy Traffmonetizer** (Implantar Traffmonetizer).

## Configuração do Docker { #docker-configuration }

- **Imagem:** `traffmonetizer/cli_v2`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7. O Docker Hub rotula todas as tags desta imagem como `linux/amd64`, inclusive as compilações ARM reais, portanto o Docker não consegue escolhê-las sozinho. O CashPilotClub implanta `arm64v8` em um worker ARM de 64 bits e `arm32v7` em um de 32 bits, conforme a arquitetura informada pelo worker. Ao executá-lo manualmente em um Raspberry Pi, use explicitamente a tag `arm64v8` (ou `arm32v7`).

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Sim | Sim | O valor de `authToken` no Local Storage do seu navegador em app.traffmonetizer.io |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Não | Não | Nome exibido no painel para gerenciamento do dispositivo (padrão: `cashpilot-{hostname}`) |
