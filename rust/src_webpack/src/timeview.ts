import { Controller } from ".";

export class TimeView {
    esp_time: HTMLDivElement
    rtc_time: HTMLDivElement
    browser_time: HTMLDivElement
    sync: HTMLButtonElement
  
    constructor(controller:Controller) {
      this.esp_time = document.getElementById("timeview_esp_time") as HTMLDivElement;
      this.rtc_time = document.getElementById("timeview_rtc_time") as HTMLDivElement;
      this.browser_time = document.getElementById("timeview_browser_time") as HTMLDivElement;
      this.sync = document.getElementById("timeview_time_upload") as HTMLButtonElement;
      this.sync.onclick = controller.syncRTCFromBrowser;
    }
  
    update(native: string, rtc: string) {
      this.esp_time.innerText = native;
      this.rtc_time.innerText = rtc;
      var date = new Date();
      this.browser_time.innerText = date.toISOString();
    }
  }