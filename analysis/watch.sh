#!/usr/bin/env bash
# Append a full analysis digest every 15 min for the observation window.
for i in $(seq 1 7); do
  echo "##### DIGEST $(date -u +%H:%M:%SZ) (cycle $i) #####"
  python3 analysis/analyze.py
  echo
  sleep 900
done
echo "##### WATCH COMPLETE $(date -u +%H:%M:%SZ) #####"
