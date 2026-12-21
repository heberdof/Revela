# 0003 GTK4 sem libadwaita, com a identidade do KoemaOS

Data: 2026-12-20
Status: aceita (Q17)

## Contexto

O pedido dizia GTK4 com libadwaita. O Onda usa GTK4 puro, com CSS próprio que segue a identidade do KoemaOS. Um editor de fotos precisa de cinza neutro em volta da foto para não enganar o olho.

## Decisão

- GTK4 sem libadwaita, CSS próprio a partir da identidade do KoemaOS (`koema-identidade`), em tons de cinza neutros.
- Escuro e Claro; nos dois, cinza médio em volta da foto; vidro escuro nos controles que ficam sobre a imagem.
- O ícone parte da família e da receita do `koema-identidade`.
- A tela é aprovada pelo dono por fotos da janela inteira, antes e depois.

## Alternativas

| Alternativa | Por que não |
|---|---|
| libadwaita | Traz o desenho do GNOME, restringe o CSS próprio e destoaria do Onda e do KoemaDE. |

## Consequências

Diálogos, preferências e listas são montados com GTK puro. A mudança Escuro/Claro é do próprio Revela.
