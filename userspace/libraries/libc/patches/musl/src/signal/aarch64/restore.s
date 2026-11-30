// Bazzulto: the kernel ignores sa_restorer and returns signal handlers to
// the vDSO sigreturn slot; this is only a fallback that jumps there.
.global __restore
.hidden __restore
.type __restore,%function
__restore:
.global __restore_rt
.hidden __restore_rt
.type __restore_rt,%function
__restore_rt:
	mov x16,#(0x1000 + 23*8) // vDSO slot SYS_rt_sigreturn
	br x16
