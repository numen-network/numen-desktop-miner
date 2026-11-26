const {contextBridge,ipcRenderer}=require('electron');
contextBridge.exposeInMainWorld('numen',{get:()=>ipcRenderer.invoke('get'),action:(name,settings)=>ipcRenderer.invoke('action',name,settings)});
