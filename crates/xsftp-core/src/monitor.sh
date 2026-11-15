LC_ALL=C
export LC_ALL
if [ "$(uname -s)" != Linux ]; then
    printf '__XSFTP_UNSUPPORTED__\n'
    exit 0
fi
printf '__XSFTP_MONITOR_1__\n__UPTIME__\n'
cat /proc/uptime || exit 1
printf '__CPU__\n'
sed -n '/^cpu/p' /proc/stat || exit 1
printf '__MEMORY__\n'
cat /proc/meminfo || exit 1
printf '__NETWORK__\n'
cat /proc/net/dev || exit 1
printf '__ROUTE__\n'
cat /proc/net/route 2>/dev/null
if [ "$1" = full ]; then
    printf '__DISKS__\n'
    df -Pk -l -x tmpfs -x devtmpfs -x squashfs -x efivarfs 2>/dev/null
    printf '__SYSTEM__\n'
    cat /etc/os-release 2>/dev/null
    printf '__HOST__\n'
    uname -n
    printf '__KERNEL__\n'
    uname -r
    printf '__ARCH__\n'
    uname -m
    printf '__MODEL__\n'
    awk '/^(model name|Hardware|Processor)[ \t]*:/ {sub(/^[^:]*:[ \t]*/, ""); print; exit}' /proc/cpuinfo 2>/dev/null
fi
printf '__END__\n'
