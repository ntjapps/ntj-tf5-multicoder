// Calls one function of a driver so that a crash inside it does not end the program. Only C code can catch such an
// exception, and no Rust code may lie between the call and the place where it is caught.
#include <windows.h>

long multicoder_guarded_call(long (__stdcall *call)(void *), void *driver, unsigned long *exception)
{
    __try {
        return call(driver);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *exception = GetExceptionCode();
        return -1;
    }
}
