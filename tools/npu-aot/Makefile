PYTHON ?= python3
OBJDUMP ?= llvm-objdump

.PHONY: test verify-objdump clean

test:
	$(PYTHON) -m unittest discover -s . -v

# Quick standalone disassembly smoke for a demo program built from the test fixtures.
verify-objdump: test
	@echo "objdump golden tests are part of the unittest suite"

clean:
	rm -rf __pycache__ npu_aot/__pycache__
