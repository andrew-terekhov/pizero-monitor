#!/bin/sh
# bench/with-args.sh "<receiver options>"   Restarts the computer mode receiver with the given options.
PI=${PI:?set PI=user@host}
ssh $PI "touch .config/pizero-monitor.env; sed -i '/^USB_ARGS=/d' .config/pizero-monitor.env
  echo 'USB_ARGS=--stats $1' >> .config/pizero-monitor.env; systemctl --user restart pizero-monitor-usb"
sleep 3
