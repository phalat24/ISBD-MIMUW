.PHONY: all test docker run pit clean

IMAGE  ?= isbd-mimuw-db:latest
PORT   ?= 8080
MEMORY ?= 10485760
PIT    := $(abspath ../../pit)

all:
	cargo build --release

test:
	cargo test --release

docker:
	docker build -t $(IMAGE) .

run: docker
	docker run --rm -p $(PORT):8080 --memory=$(MEMORY) --memory-swap=$(MEMORY) \
		-v $(PIT)/tables:/data/tables:ro $(IMAGE)

pit:
	docker run --rm --network host -v $(PIT):/pit -w /pit \
		-v isbd-pit-gocache:/root/go -e INTERFACE_VERSION=1 -e DB_PORT=$(PORT) \
		golang:1.25 go test ./tests -count=1 -db-memory $(MEMORY) $(PIT_ARGS)

clean:
	cargo clean
