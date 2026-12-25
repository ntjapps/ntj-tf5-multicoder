// Calls one function of a driver so that a crash inside it does not end the program. Only C code can catch such an
// exception, and no Rust code may lie between the call and the place where it is caught.
#include <windows.h>

// On 64-bit Windows the caller removes the arguments, so a function that takes fewer of them does not mind the rest.
long multicoder_guarded_call(long (__stdcall *call)(void *, size_t, size_t, size_t, size_t), void *driver,
                             const size_t *arguments, int *crashed)
{
    __try {
        return call(driver, arguments[0], arguments[1], arguments[2], arguments[3]);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *crashed = 1;
        return -1;
    }
}

// For the functions that take a sample rate: a double travels in another register.
long multicoder_guarded_rate_call(long (__stdcall *call)(void *, double), void *driver, double rate, int *crashed)
{
    __try {
        return call(driver, rate);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *crashed = 1;
        return -1;
    }
}
