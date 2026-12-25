CC ?= gcc
CFLAGS := -std=c11 -O2 -fPIC -Wall -Wextra -Werror -D_FORTIFY_SOURCE=0
LDFLAGS := -shared -Wl,--version-script=exports.map -pthread

TARGET := libVkLayer_bifrost_preempt.so
MANIFEST := VkLayer_bifrost_preempt.json

.PHONY: all clean

all: $(TARGET) $(MANIFEST)

$(TARGET): bifrost_preempt.c bifrost_shm.h exports.map
	$(CC) $(CFLAGS) -o $@ bifrost_preempt.c $(LDFLAGS)

$(MANIFEST): VkLayer_bifrost_preempt.json.in
	sed 's|@LIBRARY_PATH@|./$(TARGET)|g' $< > $@

clean:
	rm -f $(TARGET) $(MANIFEST)
