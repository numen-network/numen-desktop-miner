const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('numen', { chooseNodeFolder: (current) => ipcRenderer.invoke('chooseNodeFolder', current), openNodeFolder: (folder) => ipcRenderer.invoke('openNodeFolder', folder), get: () => ipcRenderer.invoke('get'), action: (name, settings) => ipcRenderer.invoke('action', name, settings) });
