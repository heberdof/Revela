# 0011 O formato e o lugar dos looks

Data: 2026-12-20
Status: aceita

## Contexto

Um look é um tratamento de cor e tom pronto, com intensidade de 0 a 100%. Ele precisa morar sob os controles da revelação: mexer na Exposição depois de escolher um look não o desfaz. Também precisa dar o mesmo caráter em fotos com luzes e cores diferentes. Mudar depois o lugar do look no pipeline, ou a regra que o junta aos controles, muda todos os looks já aprovados.

## Decisão

- **Dado, não código.** Os looks moram em `crates/revela-ajustes/looks.toml`, embutido no programa. Cada look tem um id estável, um nome em português traduzido pelo catálogo, uma família e uma tabela `edits` com as mesmas chaves do arquivo `.revela`. O que a tabela não diz fica no padrão.
- **Só tom e cor.** Um look pode mexer em Contraste, Altas luzes, Sombras, Brancos, Pretos, Temperatura, Matiz, Vibração, Saturação, nas curvas, no HSL, no Color grading e no Preto e branco. Não pode mexer em Exposição, recorte, detalhe, grão nem vinheta: esses são da foto e da pessoa. Um teste barra look que fuja disso.
- **Lugar no pipeline.** Primeiro vêm a Exposição e o equilíbrio de branco da pessoa, e a curva-base do RAW. Depois vem o look, como um passo à parte que usa as mesmas funções de tom e cor com os valores dele. Por último vêm os outros controles da pessoa. Assim o look encontra uma foto já exposta e equilibrada, e a pessoa ajusta por cima dele.
- **Intensidade.** A saída do look é misturada com a entrada na luz linear: `c = mix(c, look(c), intensidade)`. Vale para qualquer controle, inclusive os que não somam, como curvas, HSL e matizes. Ao escolher um look, ele entra a 100%, que é como ele foi aprovado.
- **No `.revela`.** O arquivo guarda o id e a intensidade, com `serde(default)`. Um id que esta versão não conhece fica no arquivo e se revela como nenhum look.
- **Nomes.** Os nomes dos looks e das famílias entram no catálogo pelo roteiro de extração, e o teste de paridade também lê `looks.toml`.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Somar os valores do look aos da pessoa | Não serve para curvas, HSL e matizes; e a Exposição da pessoa e a do look se confundiriam. |
| Look depois dos controles da pessoa | Mexer em Contraste ou Saturação passaria pelo look e mudaria o caráter dele de um jeito difícil de prever. |
| LUT 3D por look | Arquivo grande, opaco, sem nome nos controles; não se ajusta com os controles do próprio Revela. |

## Consequências

O look custa um segundo passo de tom e cor só quando há look escolhido. Os 28 looks são desenhados nessa ordem; trocar a ordem depois pede revisar todos.
