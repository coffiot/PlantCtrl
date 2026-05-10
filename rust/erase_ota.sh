#!/usr/bin/env bash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

cargo espflash erase-parts otadata --partition-table "${SCRIPT_DIR}/partitions.csv"
