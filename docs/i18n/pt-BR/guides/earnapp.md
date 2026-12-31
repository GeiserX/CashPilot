---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

!!! danger "O EarnApp proíbe a forma como o CashPilotClub o executa: leia isto primeiro"

    A central de ajuda do EarnApp afirma: **"É estritamente proibido instalar o EarnApp em máquinas virtuais
    (VMs), contêineres Docker ou serviços de hospedagem."** Ela
    cita **servidores pessoais ou domésticos** e **"qualquer dispositivo usado para fins comerciais ou
    de monetização"** como ambientes proibidos, e diz que a penalidade é
    o **encerramento da sua conta sem aviso prévio** e o cancelamento de todos os
    **pagamentos pendentes**.

    O CashPilotClub implanta cada serviço como um contêiner Docker, geralmente em um servidor
    doméstico. **Implantar o EarnApp pelo CashPilotClub significa aceitar esse risco
    conscientemente.** Este guia é mantido para que a decisão seja informada, e não para que
    o risco fique escondido atrás de um link de cadastro.

    O EarnApp oferece suporte a desktops, laptops, telefones e Raspberry Pi comuns por meio
    do próprio instalador. Se você quiser ganhar com ele, esse é o caminho que não
    coloca sua conta e seu saldo em risco, e o CashPilotClub não consegue gerenciá-lo.

## Descrição { #description }

O EarnApp, da Bright Data, permite vender sua largura de banda não utilizada para obter renda passiva. A Bright Data é a maior rede de proxies do mundo e viabiliza a coleta de dados para empresas da Fortune 500.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Pagamento mínimo | $10 |
| Frequência de pagamento | Sob solicitação (resgate automático disponível: PayPal, mínimo de $10; Wise, mínimo de $10; Amazon, mínimo de $50) |
| Métodos de pagamento | PayPal, vale-presente da Amazon, Wise |

> Altamente dependente da localização. IPs dos EUA e da UE rendem mais. Os ganhos aumentam com a largura de banda consumida.

## Saques { #cashing-out }

Ative o resgate automático uma vez e o EarnApp paga sozinho sempre que o saldo atingir o mínimo do método: PayPal $10, Wise $10, Amazon $50. Os pagamentos pelo PayPal vêm da Bright Data Ltd. Em outubro de 2026, um pagamento pelo PayPal chegou cerca de 2% abaixo do saldo resgatado.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Sim |
| Dispositivos por conta | 15 |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Linux, Android |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Crie um UUID de nó { #2-make-a-node-uuid }

Cada dispositivo precisa do próprio UUID: `sdk-node-` seguido de 32 caracteres hexadecimais minúsculos. Crie um com:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Use um UUID novo em cada máquina. Dois contêineres com o mesmo UUID contam como um dispositivo.

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilotclub }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **EarnApp**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Cole o UUID em **Node UUID** e clique em **Deploy EarnApp** (Implantar EarnApp).

### 4. Vincule o dispositivo à sua conta { #4-link-the-device-to-your-account }

É fácil esquecer este passo, e isso custa dinheiro. Um nó que nunca é vinculado
continua rodando e transportando tráfego, mas o EarnApp credita o que ele rende ao dispositivo, e não a
você. Seu saldo não muda, então parece que o nó não rende nada.

Depois de implantar, o CashPilotClub mostra o link do dispositivo no resultado da implantação.
Você também o encontra no log do contêiner (`docker logs cashpilot-earnapp`).
Uma cópia com proxy tem seu próprio UUID e roda como `cashpilot-earnapp-p<proxy id>`, então
o link dela está no log desse contêiner (`docker logs cashpilot-earnapp-p<proxy id>`).
O Docker guarda cada log desde o início do contêiner, então o link continua lá
depois que o resultado da implantação some.
Abra o link uma vez para cada dispositivo com sessão iniciada no EarnApp. A página deve
mostrar "Device successfully linked" (Dispositivo vinculado com sucesso).

Para conferir, abra **Passive income** (Renda passiva) no painel do EarnApp. Todos os dispositivos que você executa devem estar na
lista. Se algum estiver faltando, ele ainda não foi vinculado. Não há problema em vinculá-lo mais tarde: o que ele rendeu
enquanto estava desvinculado passa para o seu saldo quando você o vincula. Um dos nossos próprios nós rodou desvinculado por
95 dias, e vinculá-lo adicionou de uma só vez os ganhos de todo esse período.

Vincule novamente sempre que reimplantar com um UUID novo. Uma reimplantação que mantém o UUID não exige nada.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, imagem própria do CashPilotClub
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

A imagem não contém código da Bright Data. Na primeira inicialização, ela baixa a compilação fixada do EarnApp
do CDN da Bright Data, verifica seu sha256 e armazena a cópia em cache no volume `earnapp-data`, portanto
a primeira inicialização exige que esse CDN esteja acessível. `EARNAPP_UUID` precisa ser `sdk-node-` seguido de 32
caracteres hexadecimais minúsculos, que é o que `earnapp showid` imprime. Se `earnapp run` terminar, a
imagem o reinicia dentro do mesmo contêiner e informa isso no log: o contêiner em si
continua rodando. O EarnApp nunca devolve memória e seu consumo cresce com o tráfego, então a imagem também
reinicia `earnapp run` quando ele usa três quartos do limite de memória do contêiner: 192 MB
com o limite de 256 MB definido pelo CashPilotClub. Um dispositivo migrado de `fazalfarhan01/earnapp:lite` mantém seu
UUID e volume.

Há uma exceção à fixação: o CDN da Bright Data mantém apenas a compilação que seu instalador oferece no momento.
Se a compilação fixada não estiver mais lá e o volume não tiver uma cópia em cache, a imagem executa a compilação
indicada pelo instalador, verificada apenas com o próprio arquivo `.sha256` não assinado do CDN, e registra
que fez isso a cada inicialização. Uma cópia em cache da compilação fixada é verificada com a fixação a cada inicialização. Consulte a seção Upgrades de
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Se precisar de outra imagem, coloque-a na caixa **Advanced** (Avançado) do formulário de implantação. Para `venatum/earnapp`,
apenas a tag `lite` funciona: `venatum/earnapp` (`latest`) e `venatum/earnapp:debian` iniciam o
systemd e precisam de um contêiner privilegiado, então o CashPilotClub os recusa, assim como recusa qualquer imagem
que inicie um sistema init.

### Variáveis de ambiente { #environment-variables }

| Variável | Rótulo | Obrigatória | Secreto | Descrição |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Sim | Não | O ID do seu nó EarnApp: sdk-node- seguido de 32 caracteres hexadecimais minúsculos, como impresso por 'earnapp showid' |
