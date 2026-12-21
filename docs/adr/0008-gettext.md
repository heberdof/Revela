# 0008 gettext, com um catálogo es das Américas

Data: 2026-12-20
Status: aceita (Q11)

## Contexto

O Revela nasce em português do Brasil, inglês e espanhol das Américas. O KoemaDE e o Onda já usam gettext.

## Decisão

- gettext (`.po`/`.mo`), como o KoemaDE e o Onda.
- Catálogos `pt_BR` (texto-fonte em português, como no KoemaDE), `en`, `es`. O `es` tem vocabulário das Américas e vale para todo `es_*`; a tag no AppStream é `es`.
- Falta de tradução cai no inglês.
- O idioma segue o do sistema; um seletor nas Preferências vale ao reabrir.
- A paleta de comandos (v0.3) busca no idioma ativo e em inglês.
- Nenhum texto de tela fica fora do catálogo: rótulos, dicas, nomes acessíveis, `.desktop`, AppStream, nomes de looks e famílias. Um teste barra chave ausente ou marcador diferente entre os três.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Fluent | Segunda ferramenta de tradução no KoemaOS. |
| `es-419` em arquivo próprio | gettext não cai de `es_MX` para `es_419`; um `es` só cobre todos. |

## Consequências

Larguras dos controles não são fixas: o layout é conferido nos três idiomas desde o primeiro protótipo.
