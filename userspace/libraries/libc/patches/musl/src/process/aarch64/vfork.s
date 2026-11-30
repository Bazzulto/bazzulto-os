// Bazzulto: system calls go through the vDSO slot (0x1000 + N*8). The child
// shares this stack until it execs or exits, so x17 (not the stack) keeps
// the return address across the slot call.
.global vfork
.type vfork,%function
vfork:
	mov x0, 0x4111 // SIGCHLD | CLONE_VM | CLONE_VFORK
	mov x1, 0
	mov x17, x30
	mov x16, #(0x1000 + 67*8) // vDSO slot SYS_clone
	blr x16
	mov x30, x17
	.hidden __syscall_ret
	b __syscall_ret
