set -u
d=${AOT_DIR:-/opt/sonarqube/data/sonarless-aot} k=$SQ_AOT_KEY
if mkdir -p "$d" 2>/dev/null; then
  for f in "$d"/* "$d"/.[!.]*; do
    [ -e "$f" ] || continue
    case "${f##*/}" in "$k-web.aot" | "$k-ce.aot" | "$k.off" | "$k.rejected") ;; *) rm -rf "$f" ;; esac
  done
  if [ -e "$d/$k.off" ] && [ -n "$(find "$d/$k.off" -mmin +1440 2>/dev/null)" ]; then
    rm -f "$d/$k.off" "$d/$k.rejected"
  fi
  if [ ! -e "$d/$k.off" ]; then
    for p in web ce; do
      f="$d/$k-$p.aot"
      if [ -s "$f" ]; then
        o="-XX:AOTCache=$f -XX:+VerifySharedSpaces"
      else
        rm -f "$f"
        o="-XX:AOTCacheOutput=$f"
      fi
      if [ "$p" = web ]; then export SONAR_WEB_JAVAADDITIONALOPTS="$o"; else export SONAR_CE_JAVAADDITIONALOPTS="$o"; fi
    done
  fi
fi
exec ${AOT_ENTRYPOINT:-/opt/sonarqube/docker/entrypoint.sh}
