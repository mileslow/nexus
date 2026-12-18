# Diagram scripts

Nexus draws `.mmd`/`.mermaid` and `.dot`/`.gv` files, and Mermaid blocks in
Markdown, with these scripts. They are kept gzipped and unpacked the first
time a diagram is shown (`src/rendered.rs`).

| File | Package | Licence | SHA-256 of the unpacked file |
| --- | --- | --- | --- |
| `mermaid.min.js.gz` | [mermaid](https://github.com/mermaid-js/mermaid) 12.4.1, `dist/mermaid.min.js` | MIT | `9b5293fd4b93ee841010d1089147c585d2a29a7f9605070d2a0d8d3c32f90820` |
| `viz-global.js.gz` | [@viz-js/viz](https://github.com/mdaines/viz-js) 3.32.0, `dist/viz-global.js` | MIT; contains Graphviz (EPL-1.0) and Expat (MIT) | `b38fbaae1712eb5bf52e3e34da8f85d0b8cedff55f81bd4e2905f8e1ec77eb96` |

To update one, `npm pack` the package, then
`gzip -9 -n -c package/dist/<file> > assets/web/<file>.gz` and update this
table.
