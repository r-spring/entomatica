/* Disposable native Linux x86-64 counter probe. No libc, loader or runtime. */
.global _start
.text
_start:
    mov $10, %r12d              /* report only the failing check */
    cmpq $1, (%rsp)             /* only argv[0] */
    jne fail
    cmpq $0, 24(%rsp)           /* no environment */
    jne fail

    /* Confirm extra file descriptors are closed even when inherited
       without CLOEXEC. A zero-byte read must report EBADF. */
    mov $11, %r12d
    mov $3, %edi
descriptor:
    xor %eax, %eax
    mov %rsp, %rsi
    xor %edx, %edx
    syscall
    cmp $-9, %rax
    jne fail
    inc %edi
    cmp $256, %edi
    jb descriptor

    mov $12, %r12d
    mov $257, %eax              /* openat */
    mov $-100, %edi
    lea path(%rip), %rsi
    xor %edx, %edx
    syscall
    cmp $-1, %rax               /* EPERM, not ENOENT */
    jne fail

    mov $13, %r12d
    mov $41, %eax               /* socket(AF_INET, SOCK_STREAM, 0) */
    mov $2, %edi
    mov $1, %esi
    xor %edx, %edx
    syscall
    cmp $-1, %rax
    jne fail

    mov $14, %r12d
    mov $57, %eax               /* fork */
    syscall
    cmp $-1, %rax
    jne fail

    mov $18, %r12d
    mov $14, %eax               /* rt_sigprocmask, which Rattle needs */
    xor %edi, %edi
    xor %esi, %esi
    xor %edx, %edx
    mov $8, %r10d
    syscall
    test %rax, %rax
    jne fail

    mov $15, %r12d
    mov $9, %eax                /* mmap anonymous, private scratch */
    xor %edi, %edi
    mov $8388608, %esi
    mov $3, %edx
    mov $34, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    syscall
    test %rax, %rax
    js fail
    mov %rax, %rsi
    movb $0x31, (%rsi)
    mov $16, %r12d
    mov $1, %eax                /* send readiness byte */
    mov $1, %edi
    mov $1, %edx
    syscall
    cmp $1, %rax
    jne fail
    mov $17, %r12d
    xor %eax, %eax              /* remain blocked until released or killed */
    xor %edi, %edi
    syscall
    cmp $1, %rax
    jne fail
    cmpb $0x32, (%rsi)
    jne fail
    xor %edi, %edi
    jmp finish
fail:
    mov %r12d, %edi
finish:
    mov $60, %eax
    syscall
.section .rodata
path: .asciz "/counter-sentinel"
.section .note.GNU-stack,"",@progbits
