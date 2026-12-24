d=/opt/sonarqube/data/sonarless-aot k=$SQ_AOT_KEY
[ -e "$d/$k.off" ] && { echo off; exit 0; }
[ -s "$d/$k-web.aot" ] || { echo training; exit 0; }
if grep -l -F "$d/$k-web.aot" /proc/[0-9]*/maps >/dev/null 2>&1; then echo used; else echo rejected; fi
