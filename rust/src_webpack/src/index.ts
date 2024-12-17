
declare var PUBLIC_URL: string;
console.log("Url is " + PUBLIC_URL);


import { TimeView } from "./timeview";
import { PlantView, PlantViews } from "./plant";
import { NetworkConfigView } from "./network";
import { NightLampView } from "./nightmode";
import { TankConfigView } from "./tanks";


export class SubmitView{
  json: HTMLInputElement;
  submitFormBtn: HTMLButtonElement;
  submit_status: HTMLElement;

  constructor(controller: Controller){
    this.json = document.getElementById('json') as HTMLInputElement
    this.submitFormBtn = document.getElementById("submit") as HTMLButtonElement
    this.submit_status = document.getElementById("submit_status") as HTMLElement
    this.submitFormBtn.onclick = () => {
      controller.uploadConfig(this.json.value, (status:string) => {
        this.submit_status.innerHTML = status;
      });
   }
  }

  setJson(pretty: string) {
    this.json.value = pretty
  }
}

export class Controller {
  downloadConfig() {
    fetch(PUBLIC_URL + "/get_config")
    .then(response => response.json())
    .then(loaded => {
      var currentConfig = loaded as PlantControllerConfig;
      this.setConfig(currentConfig);
      //sync json view initially
      this.configChanged();
    })
  }
  uploadConfig(json: string, statusCallback: (status: string) => void) {
    fetch(PUBLIC_URL + "/set_config", {
      method: "POST",
      body: json,
    })
      .then(response => response.text())
      .then(text => statusCallback(text))
  }
  readonly timeView: TimeView;
  readonly plantViews: PlantViews;
  readonly networkView: NetworkConfigView;
  readonly tankView: TankConfigView;
  readonly nightLampView: NightLampView;
  readonly submitView: SubmitView;
  constructor() {
    this.timeView = new TimeView(this)
    this.plantViews = new PlantViews(this)
    this.networkView = new NetworkConfigView(this, PUBLIC_URL)
    this.tankView = new TankConfigView(this)
    this.nightLampView = new NightLampView(this)
    this.submitView = new SubmitView(this)
  }

  syncRTCFromBrowser(){
    var value: SetTime = {
      time: new Date().toISOString()
    }
    var pretty = JSON.stringify(value, undefined, 1);
    fetch(PUBLIC_URL + "/time", {
      method: "POST",
      body: pretty
    })
  }

  configChanged() {
    const current = controller.getConfig();
    var pretty = JSON.stringify(current, undefined, 1);
    console.log(pretty)
    controller.submitView.setJson(pretty);
  }

  testPlant(plantId: number) {
    var body: TestPump = {
      pump: plantId
    }
    var pretty = JSON.stringify(body, undefined, 1);
    fetch(PUBLIC_URL + "/pumptest", {
      method: "POST",
      body: pretty
    })
      .then(response => response.text())
      .then(text => console.log(text))
  }

  updateRealTimeData() {
    fetch(PUBLIC_URL + "/data")
      .then(response => response.json())
      .then(json => json as GetData)
      .then(time => {

        controller.timeView.update(time.native, time.rtc)
        controller.plantViews.update(time.moisture_a, time.moisture_b)
        setTimeout(controller.updateRealTimeData, 1000);
      })
      .catch(error => {
        console.log(error);
        setTimeout(controller.updateRealTimeData, 10000);
      });
  }

  getConfig(): PlantControllerConfig{
    return {
      network: controller.networkView.getConfig(),
      tank: controller.tankView.getConfig(),
      night_lamp: controller.nightLampView.getConfig(),
      plants: controller.plantViews.getConfig()
    }
  }

  scanWifi() {
    var ajax = new XMLHttpRequest();
    ajax.responseType = 'json';
    ajax.onreadystatechange = () => {
      if (ajax.readyState === 4) {
        this.networkView.setScanResult(ajax.response as SSIDList)
      }
    };
    ajax.onerror = (evt) => {
      alert("Failed to start see console")
    }
    ajax.open("POST", PUBLIC_URL + "/wifiscan");
    ajax.send();
  }

  setConfig(current: PlantControllerConfig) {
    this.tankView.setConfig(current.tank);
    this.networkView.setConfig(current.network);
    this.nightLampView.setConfig(current.night_lamp);
    this.plantViews.setConfig(current.plants);
  }
}
const controller = new Controller();
setTimeout(controller.updateRealTimeData, 1000);
controller.downloadConfig();



export function uploadFile() {
  var file1 = document.getElementById("file1") as HTMLInputElement;
  var loaded_n_total = document.getElementById("loaded_n_total") as HTMLElement;
  var progressBar = document.getElementById("progressBar") as HTMLProgressElement;
  var status = document.getElementById("status") as HTMLElement;
  var answer = document.getElementById("answer") as HTMLElement;

  if (file1.files == null) {
    //TODO error dialog here
    return
  }

  var file = file1.files[0];
  var ajax = new XMLHttpRequest();


  ajax.upload.addEventListener("progress", event => {
    loaded_n_total.innerHTML = "Uploaded " + event.loaded + " bytes of " + event.total;
    var percent = (event.loaded / event.total) * 100;
    progressBar.value = Math.round(percent);
    status.innerHTML = Math.round(percent) + "%";
    answer.innerHTML = "in progress";
  }, false);
  ajax.addEventListener("load", () => {
    status.innerHTML = ajax.responseText;
    answer.innerHTML = "finished";
    progressBar.value = 0;
  }, false);
  ajax.addEventListener("error", () => {
    status.innerHTML = ajax.responseText;
    answer.innerHTML = "failed";
  }, false);
  ajax.addEventListener("abort", () => {
    status.innerHTML = ajax.responseText;
    answer.innerHTML = "aborted";
  }, false);
  ajax.open("POST", PUBLIC_URL + "/ota");
  ajax.send(file);
}

let file1Upload = document.getElementById("file1") as HTMLInputElement;
file1Upload.onchange = uploadFile;

let firmware_buildtime = document.getElementById("firmware_buildtime") as HTMLDivElement;
let firmware_githash = document.getElementById("firmware_githash") as HTMLDivElement;

document.addEventListener('DOMContentLoaded', function () {
  fetch(PUBLIC_URL + "/version")
    .then(response => response.json())
    .then(json => json as VersionInfo)
    .then(versionInfo => {
      firmware_buildtime.innerText = versionInfo.build_time;
      firmware_githash.innerText = versionInfo.git_hash;
    })
}, false);


let battery_flash_button = document.getElementById("battery_flash_button") as HTMLButtonElement;
let battery_flash_file = document.getElementById("battery_flash_file") as HTMLInputElement;
let battery_flash_message = document.getElementById("battery_flash_message") as HTMLElement;
let battery_flash_progressBar = document.getElementById("battery_flash_progressBar") as HTMLProgressElement;
let battery_flash_loaded_n_total = document.getElementById("battery_flash_loaded_n_total") as HTMLElement;
let battery_flash_status = document.getElementById("battery_flash_status") as HTMLElement;


var ajax = new XMLHttpRequest();

ajax.upload.addEventListener("progress", event => {
  battery_flash_loaded_n_total.innerHTML = "Uploaded " + event.loaded + " bytes of " + event.total;
  var percent = (event.loaded / event.total) * 100;
  battery_flash_progressBar.value = Math.round(percent);
  battery_flash_status.innerHTML = Math.round(percent) + "%";
  battery_flash_message.innerHTML = "in progress";
}, false);
ajax.addEventListener("load", () => {
  battery_flash_status.innerHTML = ajax.responseText;
  battery_flash_message.innerHTML = "finished";
  battery_flash_progressBar.value = 0;
}, false);
ajax.addEventListener("error", () => {
  battery_flash_status.innerHTML = ajax.responseText;
  battery_flash_message.innerHTML = "failed";
}, false);
ajax.addEventListener("abort", () => {
  battery_flash_status.innerHTML = ajax.responseText;
  battery_flash_message.innerHTML = "aborted";
}, false);




battery_flash_button.onclick = async function () {
  //ajax.open("POST", "/flashbattery");
  //ajax.send(battery_flash_file.files[0]);

  ajax.open("POST", PUBLIC_URL + "/flashbattery?flash=true");
  ajax.send(battery_flash_file.files![0]);
};
