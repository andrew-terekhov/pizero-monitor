# labwc for bench/labwc-session.sh: docker build -t pizero-monitor-labwc -f bench/labwc.Dockerfile bench
FROM archlinux:latest
RUN pacman -Syu --noconfirm --needed labwc seatd mesa && pacman -Scc --noconfirm
# The package grants labwc file capabilities that Docker withholds, which would make exec fail.
RUN setcap -r /usr/bin/labwc
