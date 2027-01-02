cmake_minimum_required(VERSION 3.20)

# Allow passing -DARM_TOOLCHAIN_BIN=C:/ArmToolchain/.../bin or falling back to PATH.
set(ARM_TOOLCHAIN_BIN "" CACHE PATH "Directory containing arm-none-eabi-gcc")
if(ARM_TOOLCHAIN_BIN)
    set(TC_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
else()
    set(TC_PREFIX "arm-none-eabi-")
endif()

set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

if(CMAKE_HOST_WIN32 AND ARM_TOOLCHAIN_BIN)
    set(CMAKE_C_COMPILER   "${TC_PREFIX}gcc.exe")
    set(CMAKE_ASM_COMPILER "${TC_PREFIX}gcc.exe")
    set(CMAKE_OBJCOPY      "${TC_PREFIX}objcopy.exe")
    set(CMAKE_SIZE         "${TC_PREFIX}size.exe")
else()
    set(CMAKE_C_COMPILER   "${TC_PREFIX}gcc")
    set(CMAKE_ASM_COMPILER "${TC_PREFIX}gcc")
    set(CMAKE_OBJCOPY      "${TC_PREFIX}objcopy")
    set(CMAKE_SIZE         "${TC_PREFIX}size")
endif()

project(cube_stm32f407 C ASM)

set(CUBE_ROOT "C:/ST/STM32Cube" CACHE PATH "Root directory containing STM32Cube SDK clones")
set(HAL_DIR      "${CUBE_ROOT}/stm32f4xx_hal_driver")
set(CMSIS_DEV    "${CUBE_ROOT}/cmsis_device_f4")
set(CMSIS_CORE   "${CUBE_ROOT}/CMSIS_5/CMSIS/Core/Include")
set(FREERTOS_DIR "${CUBE_ROOT}/FreeRTOS-Kernel")

set(TARGET_NAME cube_stm32f407)
set(LINKER_SCRIPT "${CMAKE_CURRENT_SOURCE_DIR}/linker.ld")

set(MCU_FLAGS
    -mcpu=cortex-m4
    -mthumb
    -mfpu=fpv4-sp-d16
    -mfloat-abi=hard
)

add_executable(${TARGET_NAME}.elf
    Src/startup_stm32f407xx.s
    Src/system_stm32f4xx.c
    Src/stm32f4xx_it.c
    Src/main.c

    # STM32F4xx HAL drivers
    ${HAL_DIR}/Src/stm32f4xx_hal.c
    ${HAL_DIR}/Src/stm32f4xx_hal_cortex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_gpio.c
    ${HAL_DIR}/Src/stm32f4xx_hal_exti.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_uart.c
    ${HAL_DIR}/Src/stm32f4xx_hal_spi.c
    ${HAL_DIR}/Src/stm32f4xx_hal_i2c.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc_ex.c

    # FreeRTOS Kernel V11.1.0 (ARM_CM4F port + heap_4 + timers)
    ${FREERTOS_DIR}/list.c
    ${FREERTOS_DIR}/queue.c
    ${FREERTOS_DIR}/tasks.c
    ${FREERTOS_DIR}/timers.c
    ${FREERTOS_DIR}/portable/MemMang/heap_4.c
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F/port.c
)

target_include_directories(${TARGET_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV}/Include
    ${CMSIS_CORE}
    ${FREERTOS_DIR}/include
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F
)

target_compile_definitions(${TARGET_NAME}.elf PRIVATE
    STM32F407xx
    USE_HAL_DRIVER
    HSE_VALUE=8000000U
)

target_compile_options(${TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -ffunction-sections
    -fdata-sections
    -Wall
    -Wno-unused-parameter
    $<$<COMPILE_LANGUAGE:C>:-std=gnu11>
    $<$<COMPILE_LANGUAGE:ASM>:-x assembler-with-cpp>
)

target_link_options(${TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -T${LINKER_SCRIPT}
    -specs=nano.specs
    -specs=nosys.specs
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_BINARY_DIR}/${TARGET_NAME}.map
    -Wl,--print-memory-usage
)

target_link_libraries(${TARGET_NAME}.elf PRIVATE c m gcc)

add_custom_command(TARGET ${TARGET_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${TARGET_NAME}.elf> ${CMAKE_BINARY_DIR}/${TARGET_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${TARGET_NAME}.elf>
    COMMENT "Generating ${TARGET_NAME}.bin and printing section sizes"
)

# Extended bare-HAL peripheral test firmware (no FreeRTOS)
set(EXT_TARGET_NAME cube_stm32f407_ext)

add_executable(${EXT_TARGET_NAME}.elf
    Src/startup_stm32f407xx.s
    Src/system_stm32f4xx.c
    Src/stm32f4xx_it_ext.c
    Src/main_ext.c

    ${HAL_DIR}/Src/stm32f4xx_hal.c
    ${HAL_DIR}/Src/stm32f4xx_hal_cortex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_gpio.c
    ${HAL_DIR}/Src/stm32f4xx_hal_exti.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_uart.c
    ${HAL_DIR}/Src/stm32f4xx_hal_spi.c
    ${HAL_DIR}/Src/stm32f4xx_hal_i2c.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc_ex.c
)

target_include_directories(${EXT_TARGET_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV}/Include
    ${CMSIS_CORE}
)

target_compile_definitions(${EXT_TARGET_NAME}.elf PRIVATE
    STM32F407xx
    USE_HAL_DRIVER
    HSE_VALUE=8000000U
)

target_compile_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -ffunction-sections
    -fdata-sections
    -Wall
    -Wno-unused-parameter
    $<$<COMPILE_LANGUAGE:C>:-std=gnu11>
    $<$<COMPILE_LANGUAGE:ASM>:-x assembler-with-cpp>
)

target_link_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -T${LINKER_SCRIPT}
    -specs=nano.specs
    -specs=nosys.specs
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_BINARY_DIR}/${EXT_TARGET_NAME}.map
    -Wl,--print-memory-usage
)

target_link_libraries(${EXT_TARGET_NAME}.elf PRIVATE c m gcc)

add_custom_command(TARGET ${EXT_TARGET_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${EXT_TARGET_NAME}.elf> ${CMAKE_BINARY_DIR}/${EXT_TARGET_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${EXT_TARGET_NAME}.elf>
    COMMENT "Generating ${EXT_TARGET_NAME}.bin and printing section sizes"
)
