import { Controller } from "./main";
import {BatteryBoardVersion, BoardHardware, BoardVersion} from "./api";

export class HardwareConfigView {
    private readonly hardware_board_value: HTMLSelectElement;
    private readonly hardware_battery_value: HTMLSelectElement;
    private readonly hardware_pump_corrosion_protection: HTMLInputElement;
    private readonly fertilizer_pump_test: HTMLButtonElement;
    constructor(controller:Controller){
      (document.getElementById("hardwareview") as HTMLElement).innerHTML = require('./hardware.html') as string;

      this.hardware_board_value = document.getElementById("hardware_board_value") as HTMLSelectElement;
      this.hardware_board_value.onchange = controller.configChanged

      Object.keys(BoardVersion).forEach(version => {
        let option = document.createElement("option");
        if (version == BoardVersion.Initial.toString()){
          option.selected = true
        }
        option.innerText = version.toString();
        this.hardware_board_value.appendChild(option);
      })

      this.hardware_battery_value = document.getElementById("hardware_battery_value") as HTMLSelectElement;
      this.hardware_battery_value.onchange = controller.configChanged
      Object.keys(BatteryBoardVersion).forEach(version => {
        let option = document.createElement("option");
        if (version == BatteryBoardVersion.Disabled.toString()){
          option.selected = true
        }
        option.innerText = version.toString();
        this.hardware_battery_value.appendChild(option);
      })

      this.hardware_pump_corrosion_protection = document.getElementById("hardware_pump_corrosion_protection") as HTMLInputElement;
      this.hardware_pump_corrosion_protection.onchange = controller.configChanged

      this.fertilizer_pump_test = document.getElementById("fertilizer_pump_test") as HTMLButtonElement;
      this.fertilizer_pump_test.onclick = () => {
        controller.testFertilizerPump();
      }
    }
  
    setConfig(hardware: BoardHardware) {
      this.hardware_board_value.value = hardware.board.toString()
      this.hardware_battery_value.value = hardware.battery.toString()
      this.hardware_pump_corrosion_protection.checked = hardware.pump_corrosion_protection
    }
  
    getConfig(): BoardHardware {
      return {
        board :  BoardVersion[this.hardware_board_value.value as keyof typeof BoardVersion],
        battery :  BatteryBoardVersion[this.hardware_battery_value.value as keyof typeof BatteryBoardVersion],
        pump_corrosion_protection : this.hardware_pump_corrosion_protection.checked,
      }
    }
  }
