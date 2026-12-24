CC         ?= cc
PKG_CONFIG ?= pkg-config
CFLAGS     := -std=c99 -O2 -Wall -Wextra $(shell $(PKG_CONFIG) --cflags vecanim)
LIBS       := $(shell $(PKG_CONFIG) --static --libs vecanim)

c_minimal: main.c
	$(CC) $(CFLAGS) main.c $(LIBS) -o c_minimal

clean:
	rm -f c_minimal cloud_sync.ppm

.PHONY: clean
