// Roda no mesmo contexto do template (contextIsolation: false), antes dos scripts da página.
// Reproduz o que o CasparCG injeta em src/modules/html/html.cpp (OnContextCreated).
const { ipcRenderer } = require('electron');

window.caspar = window.casparcg = {};
window.remove = () => {
  ipcRenderer.send('caspar-remove');
  return true;
};
