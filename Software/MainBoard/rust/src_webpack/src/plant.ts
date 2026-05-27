import {Detection, DetectionPlant, DetectionRequest, PlantConfig, PumpTestResult} from "./api";

export const PLANT_COUNT = 8;

/** Format a firmware build timestamp (minutes since Unix epoch) as a human-readable date/time. */
function formatBuildMinutes(buildMinutes: number | null): string {
    if (buildMinutes === null) return "not detected";
    if (buildMinutes === 0) return "detected (no timestamp)";
    const ms = buildMinutes * 60 * 1000;
    return new Date(ms).toISOString().replace("T", " ").slice(0, 16) + " UTC";
}

import {Controller} from "./main";

export class PlantViews {
    private readonly measure_moisture: HTMLButtonElement;
    private readonly plants: PlantView[] = []
    private readonly plantsDiv: HTMLDivElement

    constructor(syncConfig: Controller) {
        this.measure_moisture = document.getElementById("measure_moisture") as HTMLButtonElement
        this.measure_moisture.onclick = async () => {
            return syncConfig.measure_moisture(false)
        }
        this.plantsDiv = document.getElementById("plants") as HTMLDivElement;
        for (let plantId = 0; plantId < PLANT_COUNT; plantId++) {
            this.plants[plantId] = new PlantView(plantId, this.plantsDiv, syncConfig);
        }
    }

    getConfig(): PlantConfig[] {
        const rv: PlantConfig[] = [];
        for (let i = 0; i < PLANT_COUNT; i++) {
            rv[i] = this.plants[i].getConfig();
        }
        return rv
    }

    update(moisture_a: [string], moisture_b: [string], sensor_a_build_minutes?: Array<number | null>, sensor_b_build_minutes?: Array<number | null>) {
        for (let plantId = 0; plantId < PLANT_COUNT; plantId++) {
            const a = moisture_a[plantId]
            const b = moisture_b[plantId]
            this.plants[plantId].setMeasurementResult(a, b)
            
            // Update firmware build timestamps if provided
            if (sensor_a_build_minutes && sensor_a_build_minutes[plantId] !== undefined) {
                this.plants[plantId].setFirmwareBuild("sensor_a", sensor_a_build_minutes[plantId])
            }
            if (sensor_b_build_minutes && sensor_b_build_minutes[plantId] !== undefined) {
                this.plants[plantId].setFirmwareBuild("sensor_b", sensor_b_build_minutes[plantId])
            }
        }
    }

    setConfig(plants: PlantConfig[]) {
        for (let plantId = 0; plantId < PLANT_COUNT; plantId++) {
            const plantConfig = plants[plantId];
            const plantView = this.plants[plantId];
            plantView.setConfig(plantConfig)
        }
    }

    setPumpTestCurrent(plantId: number, response: PumpTestResult) {
        const plantView = this.plants[plantId];
        plantView.setTestResult(response)
    }

    applyDetectionResult(json: Detection) {
        for (let i = 0; i < PLANT_COUNT; i++) {
            var plantResult = json.plant[i];
            this.plants[i].setDetectionResult(plantResult);
        }
    }
}


export class PlantView {
    private readonly moistureSensorMinFrequency: HTMLInputElement;
    private readonly moistureSensorMaxFrequency: HTMLInputElement;
    private readonly plantId: number;
    private readonly plantDiv: HTMLDivElement;
    private readonly header: HTMLElement;
    private readonly testButton: HTMLButtonElement;
    private readonly testSensorAButton: HTMLButtonElement;
    private readonly testSensorBButton: HTMLButtonElement;
    private readonly targetMoisture: HTMLInputElement;
    private readonly minMoisture: HTMLInputElement;
    private readonly pumpTimeS: HTMLInputElement;
    private readonly pumpCooldown: HTMLInputElement;
    private readonly fertilizerS: HTMLInputElement;
    private readonly fertilizerCooldownMin: HTMLInputElement;
    private readonly pumpHourStart: HTMLSelectElement;
    private readonly pumpHourEnd: HTMLSelectElement;
    private readonly sensorAInstalled: HTMLInputElement;
    private readonly sensorBInstalled: HTMLInputElement;
    private readonly mode: HTMLSelectElement;
    private readonly moistureA: HTMLElement;
    private readonly moistureB: HTMLElement;
    private readonly sensorAFwBuild: HTMLElement;
    private readonly sensorBFwBuild: HTMLElement;
    private readonly maxConsecutivePumpCount: HTMLInputElement;
    private readonly minPumpCurrentMa: HTMLInputElement;
    private readonly maxPumpCurrentMa: HTMLInputElement;
    private readonly ignoreCurrentError: HTMLInputElement;

    private readonly pump_test_current_max: HTMLElement;
    private readonly pump_test_current_min: HTMLElement;
    private readonly pump_test_current_average: HTMLElement;
    private readonly pump_test_pump_time: HTMLElement;
    private readonly pump_test_flow_ml: HTMLElement;
    private readonly pump_test_flow_raw: HTMLElement;
    private showDisabled: boolean = false;
    private readonly controller: Controller;


    constructor(plantId: number, parent: HTMLDivElement, controller: Controller) {
        this.controller = controller;
        this.plantId = plantId;
        this.plantDiv = document.createElement("div")! as HTMLDivElement
        const template = require('./plant.html') as string;
        this.plantDiv.innerHTML = template.replaceAll("${plantId}", String(plantId))

        this.plantDiv.classList.add("plantcontainer")
        parent.appendChild(this.plantDiv)

        this.header = document.getElementById("plant_" + plantId + "_header")!
        this.header.innerText = "Plant " + (this.plantId + 1)

        this.moistureA = document.getElementById("plant_" + plantId + "_moisture_a")! as HTMLElement;
        this.moistureB = document.getElementById("plant_" + plantId + "_moisture_b")! as HTMLElement;
        this.sensorAFwBuild = document.getElementById("plant_" + plantId + "_sensor_a_fw_build")! as HTMLElement;
        this.sensorBFwBuild = document.getElementById("plant_" + plantId + "_sensor_b_fw_build")! as HTMLElement;

        this.pump_test_current_max = document.getElementById("plant_" + plantId + "_pump_test_current_max")! as HTMLElement;
        this.pump_test_current_min = document.getElementById("plant_" + plantId + "_pump_test_current_min")! as HTMLElement;
        this.pump_test_current_average = document.getElementById("plant_" + plantId + "_pump_test_current_average")! as HTMLElement;
        this.pump_test_pump_time = document.getElementById("plant_" + plantId + "_pump_test_pump_time")! as HTMLElement;
        this.pump_test_flow_ml = document.getElementById("plant_" + plantId + "_pump_test_flow_ml")! as HTMLElement;
        this.pump_test_flow_raw = document.getElementById("plant_" + plantId + "_pump_test_flow_raw")! as HTMLElement;

        this.testButton = document.getElementById("plant_" + plantId + "_test")! as HTMLButtonElement;
        this.testButton.onclick = function () {
            controller.testPlant(plantId)
        }

        this.testSensorAButton = document.getElementById("plant_" + plantId + "_test_sensor_a")! as HTMLButtonElement;
        this.testSensorAButton.onclick = () => {
            const detection: DetectionRequest = {
                plant: Array.from({length: PLANT_COUNT}, (_v, idx) => ({
                    sensor_a: idx === plantId,
                    sensor_b: false,
                })),
            };
            controller.detectSensors(detection);
        };

        this.testSensorBButton = document.getElementById("plant_" + plantId + "_test_sensor_b")! as HTMLButtonElement;
        this.testSensorBButton.onclick = () => {
            const detection: DetectionRequest = {
                plant: Array.from({length: PLANT_COUNT}, (_v, idx) => ({
                    sensor_a: false,
                    sensor_b: idx === plantId,
                })),
            };
            controller.detectSensors(detection);
        };

        this.mode = document.getElementById("plant_" + plantId + "_mode") as HTMLSelectElement
        this.mode.onchange = function () {
            controller.configChanged()
        }

        this.targetMoisture = document.getElementById("plant_" + plantId + "_target_moisture")! as HTMLInputElement;
        this.targetMoisture.onchange = function () {
            controller.configChanged()
        }

        this.minMoisture = document.getElementById("plant_" + plantId + "_min_moisture")! as HTMLInputElement;
        this.minMoisture.onchange = function () {
            controller.configChanged()
        }

        this.pumpTimeS = document.getElementById("plant_" + plantId + "_pump_time_s") as HTMLInputElement;
        this.pumpTimeS.onchange = function () {
            controller.configChanged()
        }

        this.pumpCooldown = document.getElementById("plant_" + plantId + "_pump_cooldown_min") as HTMLInputElement;
        this.pumpCooldown.onchange = function () {
            controller.configChanged()
        }

        this.fertilizerS = document.getElementById("plant_" + plantId + "_fertilizer_s") as HTMLInputElement;
        this.fertilizerS.onchange = function () {
            controller.configChanged()
        }

        this.fertilizerCooldownMin = document.getElementById("plant_" + plantId + "_fertilizer_cooldown_min") as HTMLInputElement;
        this.fertilizerCooldownMin.onchange = function () {
            controller.configChanged()
        }

        this.pumpHourStart = document.getElementById("plant_" + plantId + "_pump_hour_start") as HTMLSelectElement;
        this.pumpHourStart.onchange = function () {
            controller.configChanged()
        }
        for (let i = 0; i < 24; i++) {
            let option = document.createElement("option");
            if (i == 10) {
                option.selected = true
            }
            option.innerText = i.toString();
            this.pumpHourStart.appendChild(option);
        }

        this.pumpHourEnd = document.getElementById("plant_" + plantId + "_pump_hour_end") as HTMLSelectElement;
        this.pumpHourEnd.onchange = function () {
            controller.configChanged()
        }
        for (let i = 0; i < 24; i++) {
            let option = document.createElement("option");
            if (i == 19) {
                option.selected = true
            }
            option.innerText = i.toString();
            this.pumpHourEnd.appendChild(option);
        }

        this.sensorAInstalled = document.getElementById("plant_" + plantId + "_sensor_a") as HTMLInputElement;
        this.sensorAInstalled.onchange = function () {
            controller.configChanged()
        }

        this.sensorBInstalled = document.getElementById("plant_" + plantId + "_sensor_b") as HTMLInputElement;
        this.sensorBInstalled.onchange = function () {
            controller.configChanged()
        }

        this.minPumpCurrentMa = document.getElementById("plant_" + plantId + "_min_pump_current_ma") as HTMLInputElement;
        this.minPumpCurrentMa.onchange = function () {
            controller.configChanged()
        }

        this.maxPumpCurrentMa = document.getElementById("plant_" + plantId + "_max_pump_current_ma") as HTMLInputElement;
        this.maxPumpCurrentMa.onchange = function () {
            controller.configChanged()
        }

        this.ignoreCurrentError = document.getElementById("plant_" + plantId + "_ignore_current_error") as HTMLInputElement;
        this.ignoreCurrentError.onchange = function () {
            controller.configChanged()
        }


        this.maxConsecutivePumpCount = document.getElementById("plant_" + plantId + "_max_consecutive_pump_count") as HTMLInputElement;
        this.maxConsecutivePumpCount.onchange = function () {
            controller.configChanged()
        }

        this.moistureSensorMinFrequency = document.getElementById("plant_" + plantId + "_min_frequency") as HTMLInputElement;
        this.moistureSensorMinFrequency.onchange = function () {
            controller.configChanged()
        }
        this.moistureSensorMinFrequency.onchange = () => {
            controller.configChanged();
        };

        this.moistureSensorMaxFrequency = document.getElementById("plant_" + plantId + "_max_frequency") as HTMLInputElement;
        this.moistureSensorMaxFrequency.onchange = () => {
            controller.configChanged();
        };
    }

    updateVisibility(plantConfig: PlantConfig) {
        let sensorOnly = document.getElementsByClassName("plantSensorEnabledOnly_" + this.plantId)
        let pumpOnly = document.getElementsByClassName("plantPumpEnabledOnly_" + this.plantId)
        let targetOnly = document.getElementsByClassName("plantTargetEnabledOnly_" + this.plantId)
        let minOnly = document.getElementsByClassName("plantMinEnabledOnly_" + this.plantId)

        console.log("updateVisibility plantConfig: " + plantConfig.mode)
        let showSensor = plantConfig.sensor_a || plantConfig.sensor_b
        let showPump = plantConfig.mode !== "Off"
        let showTarget = plantConfig.mode === "TargetMoisture"
        let showMin = plantConfig.mode === "MinMoisture"

        // if(this.showDisabled || plantConfig.sensor_a || plantConfig.sensor_b) {
        //     console.log("Showing plant " + this.plantId);
        //     this.plantDiv.style.display = "block";
        // } else {
        //     console.log("Hiding plant " + this.plantId);
        //     this.plantDiv.style.display = "none";
        // }

        console.log("updateVisibility showsensor: " + showSensor + " pump " + showPump + " target " + showTarget + " min " + showMin)

        // for (const element of Array.from(sensorOnly)) {
        //     if (showSensor) {
        //         element.classList.remove("plantHidden_" + this.plantId)
        //     } else {
        //         element.classList.add("plantHidden_" + this.plantId)
        //     }
        // }
        //
        // for (const element of Array.from(pumpOnly)) {
        //     if (showPump) {
        //         element.classList.remove("plantHidden_" + this.plantId)
        //     } else {
        //         element.classList.add("plantHidden_" + this.plantId)
        //     }
        // }
        //
        // for (const element of Array.from(targetOnly)) {
        //     if (showTarget) {
        //         element.classList.remove("plantHidden_" + this.plantId)
        //     } else {
        //         element.classList.add("plantHidden_" + this.plantId)
        //     }
        // }
        //
        // for (const element of Array.from(minOnly)) {
        //     if (showMin) {
        //         element.classList.remove("plantHidden_" + this.plantId)
        //     } else {
        //         element.classList.add("plantHidden_" + this.plantId)
        //     }
        // }
    }

    setTestResult(result: PumpTestResult) {
        this.pump_test_current_max.innerText = result.max_current_ma.toString()
        this.pump_test_current_min.innerText = result.min_current_ma.toString()
        this.pump_test_current_average.innerText = result.median_current_ma.toString()

        this.pump_test_flow_raw.innerText = result.flow_value_count.toString()
        this.pump_test_flow_ml.innerText = result.flow_value_ml.toString()

        this.pump_test_pump_time.innerText = result.pump_time_s.toString()
    }

    setMeasurementResult(a: string, b: string) {
        this.moistureA.innerText = a
        this.moistureB.innerText = b
    }

    setConfig(plantConfig: PlantConfig) {
        this.mode.value = plantConfig.mode;
        this.targetMoisture.value = plantConfig.target_moisture.toString();
        this.minMoisture.value = plantConfig.min_moisture?.toString() || "";
        this.pumpTimeS.value = plantConfig.pump_time_s.toString();
        this.pumpCooldown.value = plantConfig.pump_cooldown_min.toString();
        this.fertilizerS.value = plantConfig.fertilizer_s?.toString() || "0";
        this.fertilizerCooldownMin.value = plantConfig.fertilizer_cooldown_min?.toString() || "1440";
        this.pumpHourStart.value = plantConfig.pump_hour_start.toString();
        this.pumpHourEnd.value = plantConfig.pump_hour_end.toString();
        this.sensorBInstalled.checked = plantConfig.sensor_b;
        this.sensorAInstalled.checked = plantConfig.sensor_a;
        this.maxConsecutivePumpCount.value = plantConfig.max_consecutive_pump_count.toString();
        this.minPumpCurrentMa.value = plantConfig.min_pump_current_ma.toString();
        this.maxPumpCurrentMa.value = plantConfig.max_pump_current_ma.toString();
        this.ignoreCurrentError.checked = plantConfig.ignore_current_error;

        // Set new fields
        this.moistureSensorMinFrequency.value =
            plantConfig.moisture_sensor_min_frequency?.toString() || "";
        this.moistureSensorMaxFrequency.value =
            plantConfig.moisture_sensor_max_frequency?.toString() || "";

        this.updateVisibility(plantConfig);
    }

    getConfig(): PlantConfig {

        let conv: PlantConfig = {
            mode: this.mode.value,
            target_moisture: this.targetMoisture.valueAsNumber,
            min_moisture: this.minMoisture.valueAsNumber,
            pump_time_s: this.pumpTimeS.valueAsNumber,
            pump_limit_ml: 5000,
            pump_cooldown_min: this.pumpCooldown.valueAsNumber,
            fertilizer_s: this.fertilizerS.valueAsNumber || 0,
            fertilizer_cooldown_min: this.fertilizerCooldownMin.valueAsNumber || 1440,
            pump_hour_start: +this.pumpHourStart.value,
            pump_hour_end: +this.pumpHourEnd.value,
            sensor_b: this.sensorBInstalled.checked,
            sensor_a: this.sensorAInstalled.checked,
            max_consecutive_pump_count: this.maxConsecutivePumpCount.valueAsNumber,
            moisture_sensor_min_frequency: this.moistureSensorMinFrequency.valueAsNumber || null,
            moisture_sensor_max_frequency: this.moistureSensorMaxFrequency.valueAsNumber || null,
            min_pump_current_ma: this.minPumpCurrentMa.valueAsNumber,
            max_pump_current_ma: this.maxPumpCurrentMa.valueAsNumber,
            ignore_current_error: this.ignoreCurrentError.checked,
        };
        this.updateVisibility(conv);
        return conv;
    }

    setDetectionResult(plantResult: DetectionPlant) {
        const sensorADetected = plantResult.sensor_a !== null;
        const sensorBDetected = plantResult.sensor_b !== null;
        console.log("setDetectionResult plantResult: a=" + plantResult.sensor_a + " b=" + plantResult.sensor_b);
        var changed = false;
        if (this.sensorAInstalled.checked != sensorADetected) {
            changed = true;
            this.sensorAInstalled.checked = sensorADetected;
        }
        if (this.sensorBInstalled.checked != sensorBDetected) {
            changed = true;
            this.sensorBInstalled.checked = sensorBDetected;
        }
        if (changed) {
            this.controller.configChanged();
        }

        this.sensorAFwBuild.innerText = formatBuildMinutes(plantResult.sensor_a);
        this.sensorBFwBuild.innerText = formatBuildMinutes(plantResult.sensor_b);
    }

    setFirmwareBuild(sensor: "sensor_a" | "sensor_b", buildMinutes: number | null) {
        if (sensor === "sensor_a") {
            this.sensorAFwBuild.innerText = formatBuildMinutes(buildMinutes);
        } else {
            this.sensorBFwBuild.innerText = formatBuildMinutes(buildMinutes);
        }
    }
}