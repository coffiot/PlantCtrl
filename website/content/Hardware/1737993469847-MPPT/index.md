---
title: "MPPT"
date: 2025-01-27
draft: false
description: "a description"
tags: ["MPPT", "solar"]
---
# MPPT Module
If the system is powered by solar, a dedicated MPPT (Maximum Power Point Tracking) module can be added. It tries to track the best current and voltage, so that the battery gets maximized charging current.

The currently used MPPT module is based on the CN3795 and limits max current to 2.4A.

<!-- TODO: Add photo of the new modular MPPT board -->

The module has two configurable values: **Input Power Point (MPPT)** and **Output Voltage (Battery Charge Voltage)**. These are set using fixed resistors rather than potentiometers to ensure stability and reduce costs.

### Configuration
The voltages are determined by voltage dividers. The default values are:
- **MPPT Voltage:** ~17.1V (set by R2 and R5)
- **Battery Voltage:** ~14.7V (set by R8 and R1)

#### Formulas
The reference voltage for the CN3795 is 1.205V.
- $V_{MPPT} = 1.205 \times (1 + \frac{R2}{R5})$
- $V_{BAT} = 1.205 \times (1 + \frac{R8}{R1})$

Default resistor values:
- $R1, R5 = 2.491k\Omega$
- $R2 = 33k\Omega$
- $R8 = 27k\Omega$

### Status LEDs
- **D4 (Red):** Charging
- **D5 (Green):** Done / Standby

#Setup
{{< alert >}}
Note: Only protected Batteries are supported!
{{< /alert >}}
1. **Verify Resistors:** Before connecting, ensure that R2 and R8 match your solar panel's MPPT voltage and your battery's required charging voltage.
2. **Initial Test:** Supply the Ext Charge connector with a voltage higher than the MPPT setpoint (e.g., 20V) and a limited current (suggested 100mA).
3. **Check Output:** Measure the output voltage at the battery connector. It should match the calculated $V_{BAT}$.
4. **Connect Battery:** Once verified, you can connect the battery and the solar panel.
