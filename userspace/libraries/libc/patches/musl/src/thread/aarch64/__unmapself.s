// Bazzulto: system calls go through the vDSO slot (0x1000 + N*8). Neither
// call touches the stack, which munmap removes.
.global __unmapself
.type   __unmapself,%function
__unmapself:
	mov x16,#(0x1000 + 14*8) // vDSO slot SYS_munmap
	blr x16
	mov x16,#0x1000 // vDSO slot SYS_exit
	br x16
