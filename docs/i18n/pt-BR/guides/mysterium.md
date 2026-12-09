---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Categoria:** Compartilhamento de largura de banda | **Status:** Ativo
>
> **Site:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

## Descrição { #description }

O MystNodes (Mysterium Network) é uma rede descentralizada de VPN e proxy construída com tecnologia blockchain. Você ganha tokens MYST ao executar um nó que fornece serviços de VPN, proxy e coleta de dados aos usuários. Exige as capabilities NET_ADMIN, SETUID e SETGID e um dispositivo TUN, que usa dentro do próprio namespace de rede na bridge dos apps de renda protegida pela barreira. Inclui uma interface web integrada para gerenciamento do nó. Funciona tanto em conexões residenciais quanto em VPS, mas o bônus de indicação é pago apenas para nós em um IP residencial.

## Estimativas de ganhos { #earning-estimates }

| Métrica | Valor |
|--------|-------|
| Faixa mensal | $0 - $10 (estimativa) |
| Por | dispositivo |
| Pagamento mínimo | 5 MYST |
| Frequência de pagamento | Liquidação on-chain automática sempre que um nó tiver 5 MYST não liquidados |
| Métodos de pagamento | Cripto |

> Ganhos em tokens MYST. IPs residenciais rendem significativamente mais. WebUI do nó na porta 4449 para gerenciamento, publicada apenas na máquina em que roda (127.0.0.1); de outra máquina, abra primeiro um túnel SSH (`ssh -L 4449:127.0.0.1:4449 <host>` e depois acesse `http://127.0.0.1:4449`), ou coloque um proxy reverso na frente (veja **Endereço da WebUI** abaixo). VPS aceita. Importante: depois da primeira execução, defina sua carteira beneficiária (de liquidação) pela WebUI ou CLI do nó para que corresponda à sua conta mystnodes.com -- isso vincula os ganhos on-chain ao seu painel na nuvem.

> **Um nó por IP público.** O Mysterium impõe rigorosamente um nó ativo por endereço IP público. Nós adicionais no mesmo IP aparecem como off-line e não rendem nada. Não execute em um telefone se já houver um nó Docker rodando na mesma rede. Use IPs públicos separados (por exemplo, WAN dupla ou localizações diferentes) para nós adicionais. A página Fleet (Frota) avisa antes que um segundo nó seja implantado atrás de um endereço que já tem um.

> **Encaminhamento de portas recomendado.** Encaminhe a faixa UDP do nó para maximizar os ganhos; veja **Encaminhamento de portas** abaixo. Sem isso, muitas sessões de VPN e proxy não conseguem se conectar, o que reduz a renda. O nó roda na bridge protegida pela barreira do CashPilotClub, ou na sua própria rede (`CASHPILOT_CONTAINER_NETWORK`), onde as regras de firewall ficam por sua conta (veja [Isolamento](../isolation.md)), com as capabilities `NET_ADMIN`, `SETUID` e `SETGID`.

## Saques { #cashing-out }

Não há botão para pressionar. Cada nó liquida sozinho na Polygon quando tem 5 MYST não liquidados, e cerca de 21% vai para taxas (a taxa de 20% da Hermes mais uma pequena taxa de transação), então aproximadamente 3,9 MYST chegam à carteira beneficiária por liquidação. A TequilAPI de cada nó lista suas liquidações em /transactor/settle/history. O valor de "total earnings" (ganhos totais) no MystNodes cobre apenas os últimos 30 dias; não é um saldo nem um total histórico. O MYST de bônus do programa de recompensas do MystNodes não é liquidado sozinho: reivindique-o na página Rewards (Recompensas), dentro de 30 dias após a distribuição, segundo a central de ajuda do MystNodes.

## Requisitos { #requirements }

| Requisito | Valor |
|-------------|-------|
| IP residencial | Não |
| Largura de banda mínima | Nenhuma |
| GPU necessária | Não |
| Armazenamento mínimo | Nenhum |
| Plataformas compatíveis | Docker, Windows, Macos, Linux, Android, extensão de navegador |

## Instruções de configuração { #setup-instructions }

### 1. Crie uma conta { #1-create-an-account }

Cadastre-se no [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Link de indicação: o mantenedor do CashPilotClub pode ganhar uma comissão com ele.</small>

### 2. Obtenha suas credenciais { #2-get-your-credentials }

O nó em si não precisa de credenciais, e suas duas configurações têm valores padrão. O CashPilotClub entra no MystNodes com o e-mail e a senha da sua conta, em **Settings → Earnings collection** (Configurações → Coleta de ganhos); os valores de saldo e total histórico vêm do próprio nó, que o worker lê.

### 3. Implante com o CashPilotClub { #3-deploy-with-cashpilot }

Na interface web do CashPilotClub, abra **Catalog** (Catálogo) e clique em **Add** (Adicionar) na linha do **MystNodes**, ou clique em **+ Add service** (+ Adicionar serviço) na barra superior e escolha-o ali. Os dois campos têm padrões funcionais, então você pode clicar em **Deploy MystNodes** (Implantar MystNodes) como estão.

## Configuração do Docker { #docker-configuration }

- **Imagem:** `mysteriumnetwork/myst`
- **Plataformas:** linux/amd64, linux/arm64, linux/arm/v7

### Variáveis de ambiente { #environment-variables }

| Variável | Padrão | O que faz |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Os endereços do host em que a WebUI do nó (porta 4449) é publicada. Separados por vírgulas, sem espaços. |
| `UDP_PORTS` | `23000:23029` | As portas UDP que o nó usa para sessões, no formato `start:end`. Encaminhe a mesma faixa. Mantenha-a abaixo de 32768 (veja *Encaminhamento de portas*). Para voltar ao padrão depois de alterá-la, remova o serviço dessa máquina (seu volume de dados permanece) e implante novamente. |

### Encaminhamento de portas { #port-forwarding }

Cada sessão primeiro tenta alcançar o nó diretamente na sua faixa UDP e recorre
a hole punching quando não consegue, algo em que muitos compradores falham. O nó usa
apenas a faixa em `UDP_PORTS` (padrão `23000:23029`), então encaminhe exatamente essa
faixa. Crie uma regra no seu roteador:

| Campo | Valor |
|---|---|
| Protocolo | UDP |
| Portas externas | 23000-23029 (seu `UDP_PORTS`) |
| Portas internas | as mesmas, 23000-23029 |
| IP interno | o endereço LAN da máquina que executa o nó |

Antes de escolher uma faixa, leia
[Como escolher a faixa de portas UDP](../mysterium-fence.md#choosing-the-udp-port-range):
uma porta dela ocupada por outro programa impede o nó de iniciar, e uma
faixa dentro da faixa de portas efêmeras do Linux pode ser ocupada aleatoriamente. Está movendo um
nó implantado até a versão 2.0.6? Siga
[Mover seu nó Mysterium para trás da barreira](../mysterium-fence.md).

Dê a essa máquina um endereço LAN fixo (uma reserva de DHCP), ou a regra apontará
para o host errado depois de uma mudança de concessão. UPnP não funciona: o nó fica atrás
da barreira da LAN, que bloqueia o roteador, então ele não consegue pedir um
encaminhamento ao roteador. Encaminhe a faixa manualmente. DMZ é o último recurso. Uma DMZ do roteador envia
todo o restante do tráfego de entrada para o host do nó, o que pode expor outros serviços
nessa máquina à internet. Use DMZ apenas em um host dedicado, sem outros
serviços escutando, ou com um firewall no host que bloqueie o tráfego de entrada fora
da faixa UDP do nó.

O nó roda na bridge protegida pela barreira do CashPilotClub, e o worker publica a faixa
1:1 na máquina (`23000/udp` para `23000/udp`, e assim por diante), então o encaminhamento no
roteador é o mesmo de quando o nó compartilhava a rede do host.

Mantenha a faixa abaixo de 32768. As portas 32768 a 60999 são a faixa efêmera do Linux: qualquer programa na máquina (uma consulta DNS, um cliente de jogo, um navegador) pode ocupar uma delas por um instante. Na rede do host, o nó simplesmente pulava uma porta ocupada, mas o Docker publica a faixa inteira, então uma porta ocupada faz a inicialização do nó falhar. O worker então restaura o nó anterior e informa qual porta estava ocupada.

Cada sessão usa cerca de duas portas, então as 30 portas padrão comportam cerca de 15
sessões simultâneas, mais do que um nó doméstico recebe. Uma faixa de 20 a 30 portas é
suficiente. Uma faixa maior custa mais e não resolve nada. Com o proxy userland padrão
do Docker, cada porta publicada custa cerca de 2,5 MB de memória (o Docker
inicia dois pequenos processos de proxy por porta; 101 portas consumiram cerca de 250 MB);
com `"userland-proxy": false`, esses processos não existem. De qualquer forma, a
inicialização e a remoção do nó demoram mais a cada porta: 101 portas levaram 3,7 s para
iniciar e 7,1 s para remover, 300 levaram 11,7 s e 19,2 s, 1.000 levaram 51 s e
84 s. O CashPilotClub aceita uma faixa de no máximo 300 portas. Um nó que já esteja rodando
com uma faixa maior continua rodando, e sua reimplantação é recusada até que a
faixa seja reduzida. Um nó cujas sessões todas falham não está com falta de portas; veja
[Roteadores que reescrevem as portas de origem UDP](#routers-that-rewrite-udp-source-ports).
O padrão era `56000:56100` até a versão
2.0.6 e `56000:56029` nas versões 2.0.7 e 2.1.0, ambos dentro da faixa efêmera. Em uma reimplantação, um nó mantém
a faixa registrada, a menos que ela tenha mais de
300 portas. Para alterá-la, defina `UDP_PORTS` como uma
faixa livre abaixo de 32768 diferente do padrão, como `23100:23129`, mude
o encaminhamento no roteador para corresponder e reimplante. Um valor igual ao padrão é interpretado
como um campo deixado como estava, então a faixa registrada permaneceria. Para adotar
o próprio padrão, remova o serviço dessa máquina (seu volume de dados permanece)
e implante novamente.

Ou mantenha a faixa registrada e reserve-a no host, para que o kernel pare de
entregar suas portas a outros programas, e depois reimplante sem mexer no
roteador. Para
`56000:56100`, na máquina que executa o nó, primeiro leia
`sysctl net.ipv4.ip_local_reserved_ports`: se ele já listar faixas, adicione
`56000-56100` a elas, separadas por vírgulas, e use a lista inteira nos dois
comandos abaixo, ou o primeiro eliminará as reservas já existentes.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

O arquivo em `/etc/sysctl.d/` mantém a configuração depois de uma reinicialização. Uma reserva apenas
impede o kernel de entregar essas portas por conta própria: um programa na máquina
que faça bind de uma delas pelo número ainda a ocupa, e a inicialização do nó falha como
antes. O worker não consegue ler a configuração do host (ele roda na própria rede,
que tem sua própria cópia), então o aviso da página Fleet sobre a faixa permanece depois que você
a reserva; uma vez reservada a faixa, reimplante mesmo assim.

**Outro arquivo sysctl pode desfazer a reserva na inicialização.** Os arquivos são lidos
em ordem, e o último a definir `net.ipv4.ip_local_reserved_ports` prevalece. Se um
arquivo que vem depois na ordenação, como `99-something.conf`, também o definir para outro
programa, sua reserva desaparece após a próxima reinicialização, sem nenhum aviso. Encontre todos os arquivos que o definem:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Na primeira saída, a linha `reserved_ports` pertence ao cabeçalho logo acima dela.

Coloque a lista combinada inteira em um arquivo, comente a linha em todos os outros
arquivos que a definem e leia `sysctl net.ipv4.ip_local_reserved_ports` novamente
após a próxima reinicialização. Se o outro arquivo pertencer a um pacote ou ferramenta que
o reescreve, sua edição não durará: em vez disso, dê ao seu arquivo um nome que venha depois
dele na ordenação, para que a lista combinada seja lida por último. Com `systemd-sysctl` (o
primeiro comando acima), o último arquivo da saída prevalece; ele lê
`/etc/sysctl.conf` apenas por meio de um link `99-sysctl.conf`, então um arquivo cujo nome
venha depois desse, como `zz-mysterium.conf`, ainda o sobrepõe. Com
`sysctl --system` e sem systemd, `/etc/sysctl.conf` é lido depois de todos os
diretórios, e nenhum nome de arquivo vem depois dele: se a outra definição estiver lá, coloque
a lista combinada nessa linha. Se uma ferramenta reescrever o próprio `/etc/sysctl.conf`,
defina a lista combinada nas configurações dessa ferramenta, ou a próxima reescrita eliminará
sua reserva.

**Um firewall próprio em `DOCKER-USER` pode bloquear as sessões.** Quando o
nó está na bridge do CashPilotClub, os pacotes dos clientes para sua faixa UDP são encaminhados
a um contêiner, e não mais entregues ao próprio host. Eles passam pela cadeia
`DOCKER-USER` do Docker. Se a sua terminar com uma regra que bloqueia o que vem da
internet, como `-i <wan interface> -j DROP`, todas as sessões para a
faixa encaminhada serão bloqueadas ali. Adicione uma regra imediatamente acima desse bloqueio,
com sua própria interface e faixa, e abaixo de todas as regras de recusa que você já
tenha, para que elas continuem valendo. Ela devolve o pacote às próprias regras do Docker
em vez de aceitá-lo, então o filtro do Docker para portas não publicadas ainda
se aplica. Encontre a posição do bloqueio com
`sudo iptables -L DOCKER-USER --line-numbers` e insira nesse número. `cp-isolated` é a bridge que o CashPilotClub cria; em uma
rede própria (`CASHPILOT_CONTAINER_NETWORK`), use a bridge dessa rede:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

O Docker já reescreveu o destino quando um pacote chega a esta
cadeia, então `--dport` sozinho também corresponderia a outro contêiner que mapeie alguma
outra porta do host para uma porta desta faixa. A correspondência `--ctorigdstport` também verifica
a porta à qual o pacote foi enviado, e `--ctstate DNAT` verifica se o Docker o
reescreveu, algo que só ocorre com uma porta publicada. O nó publica sua faixa 1:1 e
ocupa essas portas do host, então apenas suas próprias sessões correspondem.

Depois salve a regra no local de onde sua inicialização carrega as regras (por exemplo,
`/etc/iptables/rules.v4` com `netfilter-persistent`), na mesma ordem, ou
ela desaparecerá após uma reinicialização. Compare o arquivo salvo com a cadeia ativa
(`sudo iptables -S DOCKER-USER`), porque eles podem divergir, e verifique a
cadeia ativa novamente após a próxima reinicialização.

A própria verificação do nó confirma. Anote a hora logo após a mudança,
aguarde uma nova sessão e depois leia apenas o log a partir dessa hora, para que um
sucesso mais antigo não responda por ela:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Ele deve mostrar `All ports [...] are reachable`. Essa linha cobre as portas entre
colchetes, então compare-as com sua faixa.

**Verifique.** Depois de algumas sessões, na máquina que executa o nó:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` significa que os pacotes dos compradores alcançam o nó pelo
encaminhamento. Isso não prova que as sessões funcionam: para isso, as respostas do nó
também precisam sair pelas portas que ele anunciou, e um roteador que reescreve as portas de
origem UDP impede isso enquanto esta linha continua `true` (veja
[Roteadores que reescrevem as portas de origem UDP](#routers-that-rewrite-udp-source-ports)).
Somente linhas `Method:manual Success:false`, cada uma seguida de
`Method:holepunching`, significam que o encaminhamento não funciona. O `/nat/type` do nó continua
informando `prcone` independentemente de o encaminhamento funcionar, então não se baseie nele.

O CashPilotClub também verifica isso a cada 30 minutos. Quando um nó teve pelo menos cinco
conexões diretas malsucedidas e nenhuma bem-sucedida nas últimas 6 horas, o
painel o lista em **Needs fixing** (Precisa de correção), com a faixa e o endereço a encaminhar.
O item desaparece sozinho quando uma sessão se conecta diretamente. Um nó que ainda não teve
sessões não é sinalizado. O painel recarrega a lista a cada hora ou quando
você o abre.

Na mesma rodada de 30 minutos, o worker também consulta o próprio nó, em modo somente leitura,
para obter o status de monitoramento do Mysterium e as cinco últimas sessões concluídas. Ele
lista o nó em **Needs fixing** quando o status de monitoramento é `failed`,
e quando cada uma dessas cinco sessões terminou depois de cerca de um minuto sem transportar dados. Depois de
descartar a ausência de `/dev/net/tun` ou `SETUID`/`SETGID`, ambos apontam para o
problema da próxima seção.

### Roteadores que reescrevem as portas de origem UDP { #routers-that-rewrite-udp-source-ports }

**Sintoma.** O nó está on-line, sua verificação de portas diz
`All ports [...] are reachable` e o log mostra `Method:manual Success:true`, mas ele não rende
nada. Todas as sessões terminam depois de cerca de 60 segundos com 0 byte nos dois sentidos:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` responde `{"status":"failed"}`,
`/node/monitoring-agent-statuses` mostra `connect_fail` sem
`tun_device_problem`, a verificação STUN do nó registra `NATType:restricted` onde uma
linha funcional mostra `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
e o discovery do Mysterium para de oferecer o nó à maioria dos compradores. A ausência de
`SETUID`/`SETGID` ou `/dev/net/tun` tem aparência muito parecida; descarte essas causas primeiro
com [a seção abaixo](#running-but-not-earning-monitoring-failed-quality-0).

**Causa.** O roteador na frente da máquina usa um mapeamento dependente de
endereço que é ativado depois do tráfego de entrada. Enquanto nada chegou a
uma porta externa P, os fluxos de saída originados em P mantêm seu número. Assim que qualquer pacote
externo chega a P, todos os fluxos de saída posteriores de P para um endereço
diferente saem com a porta de origem reescrita. Isso acontece independentemente de o pacote
alcançar algum destino: portas que o firewall do host bloqueia também são afetadas.

Toda sessão do Mysterium faz exatamente isso. Antes de uma sessão, a verificação de portas
do nó faz um servidor de eco enviar um pacote à porta da sessão, marcando essa porta.
O nó então responde ao comprador a partir dela, o roteador
reescreve a porta de origem da resposta, e o cliente do comprador a descarta, pois ela
veio de uma porta que o nó nunca ofereceu. A sessão é estabelecida, nunca transporta
um byte e expira. A entrada funciona o tempo todo, então toda verificação que testa
apenas a entrada passa. Uma faixa `UDP_PORTS` maior não ajuda: cada sessão
marca a própria porta antes de usá-la.

Alguns desses aparelhos (muitas vezes um equipamento de fibra do provedor com roteador integrado) também
reservam portas UDP de saída aos pares: quando mapeiam a porta P, eles retêm P XOR 1
(23000 e 23001, 23002 e 23003), e um fluxo posterior da porta parceira
sai com uma porta aleatória. Isso é real, mas secundário. Por si só, reescreveu
apenas alguns por cento das portas, e quase nenhuma em uma faixa ampla.

**Confirme.** O teste decisivo é enviar um pacote de outra rede a uma porta
e depois perguntar a um servidor STUN público qual porta ele vê para um fluxo
de saída dessa mesma porta. Ele exige uma segunda máquina fora da sua rede doméstica
(um hotspot de celular, uma VPS, a conexão de um amigo) e alguns minutos com o nó
parado, porque o nó ocupa todas as portas de `UDP_PORTS`. O CashPilotClub inclui um
pequeno script para a parte do STUN, sem dependências além do Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Execute-o em um host Linux com Docker Engine: o Docker Desktop (macOS, Windows) coloca
seu próprio NAT na frente de cada contêiner, reescrevendo todas as portas, independentemente do que
o roteador faz.

1. Na máquina do nó, baixe primeiro o script e a imagem, para que nada
   precise ser baixado enquanto o estado do roteador estiver recente:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Escolha duas portas ímpares em `UDP_PORTS`, por exemplo `23011` e `23021`, e pare o
   nó com **Stop** (Parar) no painel do CashPilotClub. Um simples `docker stop` não é
   registrado como uma parada intencional, então o worker pode iniciar o nó novamente
   no meio do teste. Portas ímpares, porque o script testa primeiro a porta ímpar
   de cada par: sua parceira par vem depois, e o efeito de pareamento
   abaixo pode reescrevê-la sem nenhum pacote externo.
3. Na máquina externa, envie um pacote para `23021` no seu endereço público
   (e nada para `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   O `nc` não consegue dizer se o pacote chegou. Para ter certeza, observe sua chegada na
   máquina do nó enquanto o envia:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Se nada aparecer, o pacote
   foi para o endereço errado ou o encaminhamento não cobre essa porta, e
   duas portas que retornem `kept` não provam nada.
4. Dentro de um minuto, na máquina do nó, execute o script nos dois pares na
   rede do host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Inicie o nó novamente com **Start** (Iniciar) no painel.

Leia apenas as duas portas ímpares. Em um roteador com esse mapeamento, `23021` retorna
`REWRITTEN` e `23011` retorna `kept`. Em um roteador funcional, ambas mantêm seu
número. Se `23011` também for reescrita, execute os passos 2 a 5 novamente com outras duas
portas ímpares: coloque a nova porta nos comandos `nc` e `tcpdump` do passo 3 e
dê a cada `--start` do passo 4 o número par imediatamente abaixo de uma das suas duas
portas. Faça o mesmo quando sua faixa `UDP_PORTS` não contiver essas portas. Se todas as portas retornarem reescritas,
algo reescreve todas as portas; veja abaixo.

Executado sem o pacote de entrada, o script encontra apenas o efeito secundário
de pareamento. Ele ainda serve para isso dentro do namespace de rede do nó, com o
nó em execução:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Em um roteador que também emparelha portas, a porta par de cada par retorna reescrita:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Em uma conexão funcional, cada porta retorna com o próprio número. Quando todas as portas
retornam reescritas, o script informa isso separadamente: trata-se de um NAT que
reescreve todas as portas (um NAT simétrico, carrier-grade NAT, uma VPN ou o
próprio NAT do Docker Desktop). O teste mede apenas portas sem encaminhamento, então não
diz se seu encaminhamento de `UDP_PORTS` alcança o nó: a própria verificação de portas
do nó faz isso. Atrás de carrier-grade NAT, nenhum encaminhamento o alcança; atrás de uma VPN,
apenas um cujo provedor encaminhe portas UDP para você.
O script termina com código
0 quando todos os pares foram testados e todas as portas mantiveram seu número, 1 quando uma foi
reescrita, 2 quando nenhum servidor STUN respondeu, e 3 quando nada foi reescrito,
mas algum par não pôde ser testado por completo (uma porta que não aceitou bind ou não obteve
resposta), então o resultado nada diz sobre pareamento; execute-o novamente com
outro `--start`. Ele termina com código 4 quando `--start` e `--pairs` não resultam em portas
reais, e 5 quando a máquina não conseguiu abrir um socket. Ele tenta primeiro o servidor STUN do Google e depois o da Cloudflare quando
o Google não responde. Envia apenas alguns pacotes a um servidor STUN público; não
mexe no nó. `--start` escolhe a primeira porta a testar (padrão 34100);
mantenha-a fora de `UDP_PORTS`, cujas portas o nó ocupa.

**Descarte o NAT do próprio host.** Os pacotes do contêiner também passam pelo NAT
do Docker no host antes de chegar ao roteador. Esse NAT mantém a porta de origem,
a menos que dois fluxos entrem em conflito nela, o que é raro, mas nesse caso ele escolhe outra e
o script informa `REWRITTEN` mesmo com um roteador funcional. A reescrita do roteador
se repete; um conflito não, então execute o script duas vezes. (O teste decisivo
acima roda na rede do host e não passa pelo NAT do Docker.)
Para observá-lo diretamente, examine a tabela de conexões do host dentro de um minuto após uma
execução (como root no host, com a ferramenta `conntrack` instalada):

```bash
conntrack -L -p udp --orig-port-src 34100
```

A segunda metade da linha é a resposta como o host espera recebê-la. Quando seu
`dport=` ainda é `34100`, o host enviou o pacote pela própria porta e
a reescrita aconteceu depois dele, no roteador. Quando difere, o NAT do host
a alterou, e o teste nada diz sobre o roteador.

**Correção.** Uma faixa `UDP_PORTS` maior não ajuda nesse tipo de roteador (veja
*Causa*). O que funciona:

1. **Modo bridge com seu próprio roteador.** Coloque o equipamento do provedor em modo bridge (alguns
   provedores chamam de modo ONT ou "router off") e faça NAT em um roteador próprio
   que mantenha as portas de origem e mapeie independentemente do endpoint (o que costuma
   ser chamado de endpoint-independent mapping ou NAT "full cone"); a maioria dos
   roteadores baseados em Linux e OpenWrt faz isso. Depois encaminhe `UDP_PORTS` no seu roteador.
   Se o próprio equipamento do provedor tiver uma configuração com um desses nomes, ativá-la
   pode ser suficiente. Custo: a casa inteira fica off-line por alguns minutos,
   e pode ser necessária a ajuda do provedor.

Tentativa sem sucesso: pular a verificação de portas do nó. Com
`traversal = "holepunching"` no `config-mainnet.toml` do nó, ele
pula o método manual e sua verificação de portas e recorre a hole punching.
Em um nó afetado, ele rodou por 90 minutos: toda troca de configuração registrou
`Method:holepunching Success:true`, mas nenhum comprador confirmou e nenhuma
sessão começou, e o monitoramento continuou com falha. As tentativas pararam depois
da resposta de configuração do nó por NATS, antes de qualquer pacote entre os pares, então parte
da causa pode estar do lado do comprador; ainda não está totalmente explicada. Não
recomendamos isso.

Execute o teste decisivo novamente depois da mudança. Quando uma porta que recebeu um pacote
de entrada mantém seu número, o monitoramento do Mysterium reavalia o nó em algumas horas,
as sessões seguintes transportam dados e o item **Needs fixing** desaparece sozinho.

### Endereço da WebUI { #webui-address }

O nó roda no próprio namespace de rede, na bridge protegida pela barreira do CashPilotClub. Sua
WebUI escuta em todos os endereços dentro desse namespace, e o worker publica
a porta 4449 nos endereços do host em `UI_ADDRESS`. Por padrão, isso é
somente `127.0.0.1`: nada fora da máquina consegue alcançá-la, e o CashPilotClub não
precisa dela. O worker lê o saldo e o total histórico do nó pela própria Tequila API do nó, dentro do contêiner.

Para colocar um proxy reverso na frente, adicione o único endereço ao qual o proxy se conecta e
mantenha `127.0.0.1` primeiro, por exemplo `127.0.0.1,172.18.0.1`:

- **Proxy no Docker na mesma máquina:** o gateway da rede Docker
  do proxy (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Somente contêineres nessa rede conseguem alcançá-lo. Crie essa rede antes de
  implantar o nó: o Docker se recusa a publicar em um endereço que o host não
  tem, e a implantação falha.
- **Proxy em outra máquina:** o endereço LAN desta máquina. Qualquer dispositivo na LAN
  poderá então alcançar a WebUI. Uma porta publicada passa pelo encaminhamento do Docker,
  então uma regra `INPUT` no host não a restringe; limite-a com uma regra na cadeia
  `DOCKER-USER`, ou mantenha o proxy na mesma máquina.

Nunca `0.0.0.0`: isso publica a WebUI em todos os endereços da máquina.
A Tequila API (4050) nunca é publicada; a WebUI a alcança de dentro
do nó.

Uma página da WebUI que carrega indefinidamente em outra máquina significa que algo no
caminho descarta a solicitação silenciosamente: NAT, um hipervisor sem encaminhamento de porta
ou um firewall. O navegador espera até expirar. Verifique duas coisas. Primeiro, a porta
4449 está publicada no endereço que você abriu (`docker ps` mostra os bindings)? Se
não estiver, uma LAN simples mostra "connection refused" imediatamente, mas um NAT ou
firewall no caminho transforma isso na espera sem fim. Segundo, se a 4449 estiver
publicada lá, um firewall no caminho ainda a bloqueia: permita-a na cadeia
`DOCKER-USER`, ou encaminhe-a no hipervisor. O túnel SSH
(`ssh -L 4449:127.0.0.1:4449 <host>` e depois acesse `http://127.0.0.1:4449`)
evita os dois problemas.

O botão **Node settings** (Configurações do nó) em my.mystnodes.com aponta para o IP local que o nó
informa. Para um nó na bridge do CashPilotClub, esse é normalmente o endereço
interno do contêiner, então o botão não consegue abrir a WebUI. Use o túnel SSH
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Defina o endereço no formulário de implantação e reimplante o nó dessa máquina; cada worker mantém
seu próprio valor. Para voltar apenas ao loopback, digite `localhost`: o formulário considera
o `127.0.0.1` preenchido previamente como não alterado e mantém o endereço registrado para essa
máquina.

### Página Activity { #activity-page }

Como o nó tem um namespace de rede próprio, a página [Activity](../activity.md) (Atividade)
o lê como qualquer outro app de renda. O tráfego que o nó encaminha para clientes
de VPN é roteado pelo kernel dentro desse namespace e não aparece nela.

## Solução de problemas { #troubleshooting }

### "Rodando, mas sem render": monitoramento com falha, qualidade 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Sintoma.** O contêiner está em execução e seus logs parecem saudáveis. O MystNodes envia a você
um e-mail dizendo *"we're temporarily unable to track its status"* (não conseguimos acompanhar o status dele no momento).
O painel não mostra pontuação de qualidade, e os ganhos ficam estagnados.

**Causa.** O nó não consegue ativar sua interface de VPN. Há duas formas de isso
acontecer, e vistas de fora elas parecem iguais: o nó ainda inicia, ainda
se registra e ainda se anuncia à rede, mas não transporta tráfego.

1. **`/dev/net/tun` não está no contêiner.** O Mysterium fornece `wireguard`
   e `dvpn` por meio dele.
2. **O contêiner não tem as capabilities `SETUID` e `SETGID`.** O nó roda
   como root e ainda configura sua interface e seu firewall por meio de
   `sudo ip ...` e `sudo iptables ...`. O sudo troca uid e gid no processo,
   e um contêiner iniciado com `--cap-drop ALL` não consegue fazer isso, a menos que essas duas
   capabilities sejam adicionadas de volta. O dispositivo pode estar presente e correto, e mesmo assim
   o nó não consegue usá-lo.

**Confirme.** Pergunte ao próprio nó. Sua Tequila API (4050) não é publicada no
host, então pergunte de dentro do contêiner:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Um dispositivo ausente (causa 1) tem esta aparência:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Com o dispositivo presente e as capabilities ausentes (causa 2), o nó informa
apenas `connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Nos dois casos, `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` retorna
`{"status":"failed"}`.

Depois verifique cada causa. Os dois comandos rodam dentro dos próprios limites do contêiner, então
eles falham exatamente quando o nó falha:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

A causa 2 também aparece no log do contêiner, na inicialização e uma vez por tentativa de
sessão:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Correção.** Se o CashPilotClub implantou o contêiner, **reimplante o Mysterium pelo
painel** no CashPilotClub v1.36.6 ou mais recente, com o worker na mesma versão.
O painel lista o nó em **Needs fixing** com um botão **Redeploy** (Reimplantar).
O catálogo declara o dispositivo e as capabilities, a reimplantação aplica ambos,
e o volume `mysterium-data` é reutilizado, então o nó mantém sua identidade.

Verifique primeiro a montagem:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Se disser `bind`, o contêiner foi criado ou alterado fora do CashPilotClub, e uma
reimplantação o moveria para o volume `mysterium-data`, que contém uma identidade
diferente. Use os passos manuais abaixo para esse contêiner.

Para um contêiner criado fora do CashPilotClub, recrie-o com o dispositivo e as
três capabilities. Monte o **mesmo** diretório ou volume de dados que o contêiner
usa agora (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); um
diferente inicia uma nova identidade de nó.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Se um proxy reverso alcançar a WebUI deste nó, adicione um `-p <address>:4449:4449` para
cada endereço ao qual ele se conecta. A proteção do worker cobre apenas nós implantados pelo CashPilotClub,
então este contêiner manual é criado, mas não iniciado, e não tem
política de reinicialização: o Docker não deve iniciá-lo antes que o worker tenha colocado a barreira
em posição. Inicie-o, agora e depois de cada reinicialização, somente quando a regra de host
da barreira estiver presente (backend nftables; no `iptables-legacy`, teste
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Isso verifica se a tabela está presente, não todas as regras nela, como o worker
faz. Uma reimplantação pelo painel não assume este contêiner: atrás
do proxy do socket do Docker, o worker não consegue parar nem remover um contêiner que não
iniciou, então a reimplantação falha até que você mesmo remova este. Um nó
implantado pelo worker mantém sua identidade no volume `mysterium-data`, então será
um novo nó, a menos que esse volume já contenha os dados deste nó.

Verifique se funcionou:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Sua identidade está segura.** Ela fica no diretório de dados montado
(`/var/lib/mysterium-node/keystore/`), não no contêiner, então recriar o
contêiner mantém a mesma identidade do nó e sua reputação acumulada. Confirme
com `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(a Tequila API escuta apenas dentro do nó); o endereço deve permanecer inalterado.

**No host**, `/dev/net/tun` precisa existir (`ls -l /dev/net/tun`). Se não
existir, carregue o módulo com `modprobe tun`.

O próprio monitoramento do MystNodes demora para reavaliar um nó depois da correção. Aguarde
várias horas antes de julgá-lo pelo painel, em vez de pelo próprio
`monitoring-agent-statuses` do nó.

> **Corrigido no catálogo.** Ele declara `/dev/net/tun` desde a v1.5.1 e as
> capabilities `SETUID` e `SETGID` desde a v1.36.6, então um contêiner implantado pelo CashPilotClub
> recebe tudo isso. Um contêiner implantado antes disso mantém sua configuração antiga
> até você reimplantá-lo pela interface.
