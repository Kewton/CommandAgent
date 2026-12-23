#!/bin/sh
echo x >> "${0%/*}/launches"
exec /bin/sleep 30
