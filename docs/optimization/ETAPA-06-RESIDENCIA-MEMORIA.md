# Etapa 06 — Residência de memória, VRAM e RAM

## 1. Baseline rastreável

Em 01/12/2026 a `main` local estava em `9541d7bb22d7f802adc1349be823290a7614986c`, oito commits à frente de `origin/main` em `24469694fc7fec5b6e85e53067f8d90ac2adf816`. A referência remota foi conferida por `git ls-remote`. Os commits da Etapa 05 são `b32564e`, `19ae3f3`, `2153acf` e `9541d7b`. A árvore rastreada estava limpa. Os dois launchers locais já eram arquivos não rastreados. O release da Etapa 05 tinha 11.688.960 bytes e SHA-256 `0D3A76868AAC24A94289201E3702148F78AFA20FB6BE67B0D56A4A5042D0C97F`, igual ao hash do relatório. A cópia de referência está em `target/stage06/victory-stage05.exe`.

A baseline de validação da Etapa 05 registra 512 testes de GPU, 565 com diagnósticos e 1.184 no workspace, com zero falhas. O teste controlado da etapa mediu `mapped()` P50/P95 de 585/703 µs com oito threads. A subida de pressão em sessão prolongada permanece pendente. [Relatório da Etapa 05](ETAPA-05-PARALELISMO.md).

## 2. Diagnóstico de RAM, VRAM e memória compartilhada

O log mais recente em `%LOCALAPPDATA%\victory\logs` é `victory-nvidia-play-20261201-183935-14568.log`, SHA-256 `C0D6503E243FC59329389941846DAA0AF68E17A3BE82C4F5DE62B0D1D681A00D`. Identificação histórica: Etapa 04, política adaptativa desativada, relatório da etapa com 27 janelas 3D pesadas. O arquivo não registra SHA Git do binário. Os demais logs disponíveis são anteriores. A validação prática das Etapas 05 e 06 ainda precisa de uma execução pareada com builds identificados. [Relatório da Etapa 04](ETAPA-04-OTIMIZACAO-CPU.md).

| Métrica histórica da Etapa 04 | Observação |
|---|---:|
| FPS real médio em janelas 3D pesadas e melhor média de janela | ~8,6 / 11,8 |
| RAM física disponível e commit disponível, mínimos | 24 / 335 MiB |
| Uso DXGI não local e local, picos | 7.045 / 4.626 MiB |
| Memória privada do processo, pico | 19.028 MiB |
| Staging em quarentena, pico | 913 MiB |
| Spans lógicos dos mirrors | ~848 MiB |
| `MakeResident`, último agregado cumulativo | 28.000 chamadas, 18.873,7 ms no total, maior 347,7 ms |
| `mapped()`, último agregado cumulativo | 23.400 chamadas, 5.158,9 ms no total, maior 228,2 ms |
| Slots pendentes no encerramento e idade máxima observada | 14.806 / 188,721 s |
| Notificações periódicas de falta de espaço | 30, conforme análise histórica |

Os picos são valores independentes no tempo. O processo inclui título, camada e driver em modo usuário. Em GPU discreta, o segmento DXGI local mede uso do processo no segmento dedicado e o não local mede o segmento compartilhado. Em UMA, o segmento local pode estar em RAM e o orçamento não local pode ser zero. A memória compartilhada pode sobrepor-se ao consumo físico e ao commit. `Working set` mede páginas presentes no processo, enquanto `private bytes` mede commit privado. O commit do sistema abrange todos os processos e o kernel. O log histórico usava `ullAvailPageFile`, o commit disponível para o processo. A nova linha registra separadamente o headroom do sistema. Capacidade nominal, orçamento DXGI, tamanho de recurso, residência e uso de espaço virtual têm escopos diferentes. [Orçamentos DXGI](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/ns-dxgi1_4-dxgi_query_video_memory_info) · [Estratégias de memória D3D12](https://learn.microsoft.com/en-us/windows/win32/direct3d12/memory-management-strategies) · [Contadores de memória do Windows](https://learn.microsoft.com/en-us/windows/win32/memory/memory-performance-information).

## 3. Mapa de propriedade e consumo

| Categoria | Proprietário e vida útil | Medição e recuperação |
|---|---|---|
| Recursos e heaps criados pelo título | O título controla o conteúdo e as referências. A camada retém handles e pode manter uma cópia D3D12 própria. | DXGI e contadores de processo incluem custos do título. A camada pode gerir sua cópia conforme o contrato de atualização e publicação. |
| Texturas committed | `resource.rs` mantém cópias e dependências. O recurso possui o backing. | `resource::KINDS` estima bytes por uso. É uma atribuição lógica, sujeita a alinhamento e overhead do driver. |
| Texturas placed e heaps locais | `pool.rs` possui heaps de 64 MiB. O último dono COM da textura devolve a parcela. | Contar o heap físico uma vez. Uma parcela livre é reutilizável. Um bloco completamente livre é elegível à liberação. |
| Texturas reserved e tile heaps | `tiles.rs` liga tiles físicos de 64 KiB a partes de um espaço virtual. O dono retém as vinculações até a aposentadoria. | `tiles::STATS` acompanha extensão virtual, tiles dados, backing do pool e heaps devolvidos. Somar backing uma vez. Blocos com tiles vivos exigiriam migração e sincronização para compactar. |
| Staging de texturas | `texture.rs` possui `Arc<Staging>`, buffer committed ou parcela de upload mapeado de 64 MiB. A fila `texture/ahead.rs` possui o job e as listas possuem referências durante cópia e reset. | `STAGED` registra payload vivo, incluído no backing dos blocos quando pooled. `held`, `resting` e `free` particionam o backing do staging. Resting conserva a quarentena de 2.500 ms após a devolução. |
| Uploads, readbacks e scratch | `host.rs`, `host/send.rs`, `upload.rs` e `shadow.rs` mantêm buffers e chunks por lista ou voo. Os caminhos que leem o resultado seguem suas fences. | `ALIVE`, tentativas/falhas de upload e tamanho de scratch idle. Readbacks em uso seguem a lista e a cópia pendente. Ainda falta um censo de backing de todos os tamanhos por direção. |
| Buffer mirrors em L0 e, quando usados, cópias de card | `shadow.rs` mantém regiões de memória do título e as cópias, com coerência CPU/GPU por envio e retorno. `ahead.rs` cria buffers de 64 KiB e transfere a propriedade quando requisitados. | `live_span_bytes` é o span lógico dos mirrors, que pode diferir do backing. O estoque de pré-alocação ainda sem uso tem contador próprio e pode ser liberado. Mirrors ativos preservam a fonte de dados e os bytes do título. |
| Snapshots CPU | `shadow.rs` mantém snapshots ativos para comparar alterações e um pool de `Vec` ociosos de capacidade reutilizável. | `idle_snapshot_capacity_bytes` mede a capacidade das alocações ociosas, incluída na visão do processo. Não estima a sua residência física. A recuperação após OOM continua podendo soltar os ociosos. |
| Render targets, depth e swap chain | `resource.rs` conserva cópias escritas pela GPU. O swap chain possui seus buffers além das referências do host. | Classes de `KINDS` e reservas de `targets_room_kept` são visões de uso e admissão. Conteúdo exclusivamente no host exige preservação. |
| Command allocators e listas | `host.rs` recicla listas após conclusão, com trim e aposentadoria de allocators antigos. | Contagem de listas e fila de aposentadoria. O backing interno do allocator é do driver e não possui medida direta por objeto nesse caminho. |
| Descriptor heaps e referências de slots | `descriptor/host.rs` mantém heaps e cópias visíveis e referencias ligadas aos slots. Publicação após upload depende da fence. | Heaps consomem backing do driver. Referências aposentadas podem apontar para objetos já contados e não permitem inferir bytes recuperáveis. |
| Voos e aposentadoria | `host.rs` retém objetos em listas e `RETIRED` até a marca de submissão e o lag conservador. A Etapa 05 acorda o envio antes do teardown. | Censo amostral distingue registros anteriores ou posteriores à marca concluída. Uma entrada anterior à marca pode estar no lag, retida na fila ou aguardando o helper. A memória de todas as filas em voo não cabe num total de bytes deduplicado. |
| Memória virtual do título e da camada | `victory-hle/src/modules/xmem.rs`, `upload.rs` e mapeamentos usam reservas e commits separados. A API D3D12 também reserva endereços GPU. | A extensão de texturas reserved já tem contador. A reserva total de VA do processo ainda não é categorizada por proprietário. |
| Driver, WDDM e Windows | Controlam backing interno, residência efetiva, paginação e budgets do processo. | DXGI por segmento, RAM/commit do Windows, working set e commit privado do processo. Rastreamento ETW de VidMm/hard faults é necessário para atribuir I/O de paginação e estocagem interna. |

Para comparar ocupação recuperável, usar blocos integralmente livres, estoque ainda sem uso e capacidade de snapshots ociosos em seus respectivos domínios. Os spans dos mirrors, os bytes de staging vivo e as referências aposentadas servem para diagnosticar retenção. Somar essas métricas aos totais de DXGI, RAM ou commit duplicaria backing.

## 4. Gargalos demonstrados e hipóteses

- **Staging fragmentado e temporariamente indisponível.** A amostra de pico de resting tinha 16 blocos, 1.024 MiB de backing, 913 MiB em quarentena, 28 MiB em uso e 82 MiB livres, com arredondamento por campo. Perto do fim, o pool local de texturas tinha 406 MiB livres em 1.206 intervalos. O maior era 11.712 KiB, com zero heaps vazios. A soma dos buracos não representa o maior pedido atendível nem bytes que possam sair do pool. O first-fit de staging podia ocupar um bloco vazio antes de tentar espaço compatível num bloco parcialmente ocupado, reduzindo a chance de devolver backing inteiro.
- **Pressão compartilhada e latência de residência.** Escassez física, commit baixo e pausas longas coincidiram historicamente. `MakeResident` mede tempo de parede na chamada do driver. `mapped()` inclui mutex, montagem inicial, submissão e espera de uma fila de cópia. Os logs da Etapa 04 não permitem decompor os 347,7 ms em I/O de paginação, trabalho do driver, contenção externa ou fragmentação física. A nova instrumentação mede os trechos da camada observáveis sem ETW.
- **Estoque inativo.** A Etapa 05 bloqueava novas pré-alocações L0 sob pressão de RAM, mas buffers nunca requisitados podiam ficar no estoque. O estoque inicial padrão soma até 256 MiB por segmento e o estável até 64 MiB por segmento, usando tamanhos nominais. A participação desse estoque no pico histórico não era atribuível pelos logs. Mirrors ativos e snapshots usados para coerência têm custos distintos.
- **Fila e publicação.** A fila já deduplica por slot e geração, cancela escritas substituídas e intercala antigos, recentes e rechecks. Estar pendente pode representar falta de backing, memória ainda não mapeada, promoção parcial, upload em curso ou recheck. Cancelamentos são eventos e retries contam novas tentativas. Por exemplo, a última janela registrou 51.011 retries, 18.292 eventos de `room_held`, 503 admissões e 83 publicações. As janelas medem coortes distintas. A idade máxima de um pendente não representa P99 de latência de todos os pedidos válidos.

## 5. Alternativas avaliadas

| Alternativa | Decisão nesta etapa |
|---|---|
| Evict/EnqueueMakeResident agrupado em objetos ativos | Adiado. Exige rastrear o objeto `Pageable` que possui o backing, as dependências entre filas, toda referência em voo e o balanceamento de MakeResident/Evict. A associação a uma lista temporária também pode reter o backing. [Residência no D3D12](https://learn.microsoft.com/en-us/windows/win32/direct3d12/residency). |
| Encurtar a quarentena ou o lag de aposentadoria | Mantidos. A Etapa 05 e as investigações de perda de dispositivo descrevem acessos tardios. A evidência desta etapa sustenta recuperação de objetos vazios, fora da janela de risco. |
| Substituir mirrors ou snapshots ativos por readback em todos os casos | Adiado. O conteúdo recente pode existir apenas na GPU ou no snapshot e uma cópia adicional pode aumentar a latência e o backing. A política 02.2 já reutiliza snapshots e evita churn de scratch entre classes. |
| Ordenar novamente a fila ou demover mipmaps quando cheia | Mantidos o aging, o cancelamento, a publicação e as promoções da Etapa 03. Um adiamento de staging na Etapa 06 reutiliza a via de retry que intercala pedidos sem baixar qualidade ou sobrescrever descritor ainda válido. |
| Compactar heaps parcialmente ocupados por migração | O staging prefere um bloco parcialmente usado com faixa compatível antes de um vazio. O pool de tiles já usa best-fit. A estratégia só realoca pedidos novos e não copia dados vivos. |

## 6. Implementação e política de admissão

- `VICTORY_RESIDENCY=1` ativa o experimento. A variável ausente ou `0` mantém a política convencional. `VICTORY_ADAPTIVE_MEMORY` continua independente e padrão `0`. O experimento aplica-se aos estoques especulativos, ao staging e a blocos vazios.
- A amostra de pressão entra a partir de 90% em cada segmento. Para recuperar, são necessárias três amostras consecutivas abaixo de 83% no local e de 82% no segmento de uploads. A banda de upload também entra com RAM física disponível até 2 GiB ou commit disponível até 3 GiB e recupera a partir de 4 GiB de RAM e 5 GiB de commit. Em UMA, a banda de upload usa o segmento local. Budget zero tem razão indisponível. As bandas têm fallback de RAM/commit para uploads e mantêm a última pressão local até obter amostras válidas. O sweep usa o orçamento efetivo, cujo teto de configuração existente só o reduz. Nenhuma reserva DXGI é solicitada.
- Sob pressão de upload, staging especulativo continua a usar parcelas compatíveis. Sem faixa, o slot fica pendente, inclusive na rota de fallback committed. O passe segue para outros slots quando o bloqueio é de orçamento. Uma falha real de OOM mantém o backoff e o tratamento obrigatório das Etapas 02–02.2. O FIFO de espaço do modo adaptativo continua disponível para quem o ativar.
- O limite de blocos vazios de staging é o menor entre o limite até então aplicável e a capacidade proporcional. A capacidade proporcional usa aproximadamente um bloco por 8 GiB de RAM e por 2 GiB de budget do segmento de uploads, entre 1 e 8. Se a amostra DXGI inteira estiver indisponível, aplica-se o último teto proporcional, inicialmente dois blocos. Pressão de uploads retém no máximo um vazio, sujeita ao trim já existente para commit crítico. Pressão local faz o pool de texturas manter um bloco vazio. O sweep remove blocos inteiramente livres dentro do lock, soltando seus objetos fora dele.
- O trabalhador de pré-alocação pausa o segmento pressionado e devolve objetos ainda sem uso em lotes de até 128 buffers, deixando até 256 como reserva para trabalho obrigatório. O refill volta após a histerese pelo trabalhador existente. As fences, os tickets de coalescing, as barreiras, a quarentena e o lag de aposentadoria conservam seus contratos.

## 7. Arquivos

| Arquivo | Alteração |
|---|---|
| `crates/victory-gpu/src/residency.rs` | Perfil experimental, histerese e recuperação, contadores de orçamento, memória do sistema e histogramas |
| `crates/victory-gpu/src/host.rs` | DXGI bruto e efetivo, identificação UMA, censo de aposentadoria e decomposição de stalls |
| `crates/victory-gpu/src/ahead.rs` | Controle de prewarm por segmento e devolução dos buffers nunca requisitados |
| `crates/victory-gpu/src/pool.rs` e `texture.rs` | Admissão especulativa, ocupação de blocos, quarentena preservada e fallback |
| `crates/victory-gpu/src/draw.rs` | Retry de staging por falta de orçamento no passe de slots |
| `crates/victory-gpu/src/shadow.rs` | Capacidade ociosa de snapshots |
| `crates/victory-gpu/src/tiles.rs` e `pool/stage06_tests.rs` | Ajuste de chamada em benchmark preexistente e testes e benchmark da Etapa 06 |
| `docs/ROADMAP.md` | Residência na Etapa 06 e shaders na Etapa 07 |

## 8. Telemetria e interpretação

A amostragem agregada acontece junto ao medidor a cada ~5 s de atividade. O perfil atualiza no sweep a cada ~1 s quando há submissão. Um período sem presents pode alongar a janela registrada.

| Campo | Unidade e semântica |
|---|---|
| `local_budget_dxgi_bytes`, `local_budget_effective_bytes`, `nonlocal_budget_bytes`, `*_usage_bytes` | Bytes no nó 0. Uso corrente do processo segundo DXGI. O campo efetivo inclui o teto local quando configurado. |
| `host_system_bytes` | Tuplas `([RAM livre, RAM total], [commit livre, limite de commit])`, bytes, de `K32GetPerformanceInfo`. |
| `working_set_bytes`, `private_bytes` | Bytes do processo inteiro. Reusa os valores da linha histórica. |
| `pressure_mask`, `transitions_total`, `staging_budget_deferrals` | Bits 0 local e 1 upload, transições acumuladas da máscara, tentativas de crescimento adiadas durante a janela. |
| `never_used_ahead_bytes`, `ahead_released_bytes_total` | Estoque e devolução acumulada, por L0 e card, em bytes nominais. |
| `texture_empty_blocks`, `staging_empty_blocks`, `released_*_blocks_total` | Blocos de 64 MiB. Multiplicar por 67.108.864 para estimar backing removido do pool. O driver pode manter páginas em seu próprio cache. |
| `staging_free_ranges`, `staging_largest_free_bytes` | Quantidade de faixas livres e tamanho da maior. A linha existente `pool state` inclui capacidade, resting e tamanho das faixas de textura. |
| `retired_total_scanned_protected_lag` | Registros totais, primeiros examinados (até 4.096), registros com submissão além da concluída e restantes dessa amostra. Uma entrada não equivale a uma alocação única. |
| `make_resident_us`, `mapped_lock_us`, `mapped_queue_us`, `mapped_fence_us` | `[amostras, P50, P95, P99]` em µs e limite superior da faixa logarítmica. Mutex inclui chamadas coalescidas. Queue inclui operações sob o lock, inicialização e fence quando houve espera. Fence é um subconjunto da duração da queue. |
| `make_resident_sum_us_total`, `make_resident_failed` | Tempo acumulado desde o início do processo dentro da API e falhas na janela. O contador de sucesso explícito é o total de amostras da janela menos falhas, sujeito à corrida de coleta. As destruições de backing são contadas nos campos dos pools e estoques. |
| `streaming telemetry (5s)` | Admissão, conclusão GPU e publicação medidas em janelas e em ms, cada uma com volume e P50/P95/P99. `room_held` é evento de falta de espaço local. `heaps_returned` e promoções são contadores acumulados de tiles. |

`None` marca orçamento ou censo indisponível. Os contadores são observacionais. Amostras tomadas em threads concorrentes ao trocar a janela podem cair na janela vizinha. Etapas de tempo aninhadas não devem ser somadas.

## 9. Protocolo experimental e integridade

O benchmark `stage06_release_residency_audit` usa processos novos, 16 rodadas de aquecimento e 160 medidas por caso, RTX 3050 da máquina de referência e `VICTORY_ADAPTIVE_MEMORY=0`. Em A, o alocador reproduz a política relevante da Etapa 05, first-fit e teto convencional de oito blocos vazios quando há espaço local. Em B, o mesmo executável habilita o empacotamento e a decisão experimental de spare por pressão. A comparação isola o mecanismo no mesmo harness, com o mesmo layout pré-fragmentado e trabalho D3D12. O binário histórico da Etapa 05 é a referência para o futuro ensaio de sessão completa.

Capacidade inicial de 256 MiB em quatro blocos por caso, dois parcialmente preenchidos. A pressão baixa, moderada, alta e variável é injetada em uma instância isolada do perfil. O relógio da quarentena também é simulado. A criação de backing, cópia, readback, fences e amostra DXGI são reais. Cada cópia verifica 4.096 bytes. Os testes determinísticos exercitam reaproveitamento após quarentena, preservação da reserva de pedido compatível, substituição de geração, via obrigatória e histerese. A suíte do workspace oferece casos de tiles parcialmente residentes, publicação, falhas recuperáveis, integridade pixel a pixel, sincronização e concorrência.

O benchmark requer GPU ociosa, RAM física livre de pelo menos 4 GiB e commit de 6 GiB. A verificação usa amostras de utilização antes de iniciar. A sentinela do processo observa a RAM abaixo de 768 MiB por 3 s, commit abaixo de 1.536 MiB, não local em pelo menos 90% do budget, saúde do dispositivo e limite de 10 s sem trabalho concluído. Falhas de alocação interrompem os testes de carga. Injeções de OOM existentes são testes de erro controlado.

### Resultados A–B–B–A em release

As quatro passagens terminaram sem acionar a sentinela. As duas leituras de GPU antes de cada início registraram 0–2% de utilização. A RAM disponível no início variou de 6,22 a 6,30 GiB, o commit do sistema de 17,55 a 17,62 GiB. DXGI informou orçamento local de 5.233 MiB e não local de ~7.386 MiB. O uso não local inicial foi ~23 MiB em cada processo. Durante as amostras após aquecimento, os valores por modo foram iguais nas duas passagens.

| Pressão injetada | Staging alocado A → B | Staging em blocos inteiramente livres A → B | Pico DXGI não local do processo A → B | Blocos soltos em B por passagem |
|---|---:|---:|---:|---:|
| Baixa fixa | 256 → 256 MiB | 64 → 128 MiB | 281 → 281 MiB | 0 |
| Moderada fixa | 256 → 256 MiB | 64 → 128 MiB | 281 → 281 MiB | 0 |
| Alta fixa | 256 → 192 MiB | 64 → 64 MiB | 281 → 217 MiB | 1 |
| Variável | 256 → 192 MiB | 64 → 64 MiB | 281 → 217 MiB | 1 |

Sob pressão alta e variável, B liberou 64 MiB de backing, uma redução de 25% no staging e de 22,8% no pico DXGI não local do processo medido depois do aquecimento. O total não local inclui os ~23 MiB iniciais. O uso durante a preparação dos quatro blocos foi equivalente. Em pressão baixa e moderada o empacotamento concentrou as alocações vigentes, deixando dois blocos inteiros livres dentro do teto, com a mesma memória alocada. A meta de redução de memória ociosa recuperável segue em aberto.

O tempo inclui retirada da parcela e trim. Exclui preparação inicial dos blocos, gravação da cópia, espera de GPU e readback. Valores abaixo são P50/P95/P99 em **µs**, com 160 amostras por célula e posto mais próximo.

| Pressão | A1 | B1 | B2 | A2 |
|---|---:|---:|---:|---:|
| Baixa | 0,5 / 1,0 / 1,4 | 0,4 / 1,2 / 2,0 | 0,9 / 1,1 / 1,3 | 0,4 / 1,4 / 2,9 |
| Moderada | 0,5 / 1,0 / 1,4 | 0,3 / 1,0 / 1,5 | 0,9 / 1,7 / 4,5 | 0,8 / 1,5 / 2,6 |
| Alta | 0,6 / 1,0 / 1,4 | 0,3 / 0,6 / 1,1 | 0,8 / 1,1 / 1,4 | 0,5 / 1,0 / 4,4 |
| Variável | 0,5 / 1,0 / 1,3 | 0,3 / 0,6 / 1,3 | 0,6 / 1,1 / 4,2 | 0,6 / 1,0 / 2,0 |

Houve P99 maiores no segundo B sob pressão moderada e variável, de 4,5 e 4,2 µs. As duas passagens mostram variação suficiente para exigir medidas adicionais antes de concluir sobre regressão de cauda ou ganho de latência. Esse tempo do alocador não demonstra a meta de redução de 30% nos piores `MakeResident`. O teste mediu 2.560 cópias após aquecimento e verificou todas as 2.816 cópias, com zero divergências. O executável release de testes da Etapa 05 e o da Etapa 06 com o perfil ativo também completaram 7/7 testes selecionados por `stage05_`, incluindo integridade byte a byte, pixel a pixel e coalescing. O benchmark próprio da Etapa 05 figurou como ignorado nos dois filtros.

Para reprodução, usar `cargo test --release -p victory-gpu --lib stage06_release_residency_audit --no-run` e executar o binário de testes indicado com `stage06_release_residency_audit --ignored --nocapture --test-threads=1` em cada passagem. Configuração usada: `VICTORY_ADAPTER=RTX`, `VICTORY_ADAPTIVE_MEMORY=0`, `VICTORY_BUFFERS_AHEAD=0`, `VICTORY_WAIT_RESIDENT=1`, com `VICTORY_RESIDENCY=0,1,1,0`. O wrapper verificou duas amostras consecutivas de GPU de até 5%, espaçadas por 1 s. Os logs brutos são `target/stage06/benchmark-{A1,B1,B2,A2}.log`.

| Caso | Cobertura |
|---|---|
| Baixa, moderada, alta e variável | Budget não local injetado a 50%, 83%, 91% e alternância 91%/50%. Cada rodada realiza cópia GPU e readback. Verificação lógica de histerese também usa orçamentos menores que as capacidades nominais. |
| Rajadas, streaming contínuo e fragmentação | Testes de rajada de staging da Etapa 02.2, testes de spans e staging com compatibilidade contígua, e benchmark com estoque pré-fragmentado e 176 pedidos sucessivos por cenário. |
| Fences, quarentena, tiles e readback | Testes de scratch sob cópia atrasada, staging em quarentena, tiles de texturas reserved e reaproveitamento em pool existente. Suite D3D12 verifica bytes e pixels após a sincronização. |
| Substituição, obsolescência, cancelamento e starvation | Testes do índice da fila e do retry, geração substituída e reserva do pedido antigo que cabe enquanto chegam pedidos jovens. Staging livre compatível e pedidos obrigatórios continuam elegíveis. |
| Recuperação, OOM e concorrência | Testes de amostras consecutivas para recuperação, retry condicionado à liberação ociosa e propagação de falha obrigatória. Suítes das Etapas 04–05 verificam concorrência e coalescing. |

## 10. Validação automatizada e release

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | OK |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 516 passaram, 0 falharam, 45 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 569 passaram, 0 falharam, 45 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.188 passaram, 0 falharam, 58 ignorados |
| `cargo clippy -p victory-gpu --all-targets` | OK, zero warnings |
| `cargo xtask policy` | OK, 310 arquivos |
| `cargo build --release -p victory` | OK, `victory.exe` com 11.712.000 bytes |

O total do workspace agrega as suítes principais, incluindo doctests, e exclui os subtestes já contabilizados por seus testes pais. Os ignorados permanecem visíveis nos logs de cada comando. O workspace emitiu dois avisos `linker_messages` para o texto em stdout do linker MSVC sobre criação dos arquivos `.lib` e `.exp` do binário `victory` e do seu test harness. O release emitiu um aviso da mesma classe. Os logs estão em `target/stage06`.

SHA-256 de `target/release/victory.exe` **`54056F4861530AEA7F8193932247FE8C89A70E30271807FC24800BAEBD0F4658`**.

## 11. Compatibilidade e próximos passos

Faixas de 4, 6, 8 e 12 GiB de VRAM e 16, 24, 32 e 64 GiB de RAM entram na matriz lógica com budgets efetivos variáveis. O teste de UMA usa orçamento local simulado. O hardware de referência é uma RTX 3050 Laptop de 6 GiB, 16 GiB de RAM e driver 621.40. As demais configurações ainda precisam de validação física. O objetivo de 30 FPS reais permanece no roadmap.

A banda de uploads pode adiar prefetch em períodos prolongados sem espaço compatível. O microbenchmark testa uma geometria controlada de pool e não mede a latência de publicação em cena. É necessária uma sessão pareada com carga autorizada, builds identificados, mesmos ajustes, warm-up e tempo de observação, incluindo os mecanismos adaptativos em combinações separadas. Registrar hard faults e VidMm com ETW, eventos de publicação e tempo de frame real para medir P95/P99, identificar stalls de paginação e avaliar as metas de 20% de memória e 30% de stalls. Decisões sobre propagação de novos limites para recursos vivos ficam para essa evidência.

Para a Etapa 07, medir separadamente compilações frias e quentes, working set e commit durante rajadas de compilação, crescimento de cache e P95/P99 do tempo de criação de pipelines. Controlar o estado de memória e a concorrência para distinguir custo de compilação de paginação.
