cmake_minimum_required(VERSION 3.20)

# Optional override: -DARM_TOOLCHAIN_BIN=C:/ArmToolchain/bin
if(DEFINED ARM_TOOLCHAIN_BIN)
    set(TOOLCHAIN_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
else()
    set(TOOLCHAIN_PREFIX "arm-none-eabi-")
endif()

set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

if(WIN32 AND DEFINED ARM_TOOLCHAIN_BIN)
    set(CMAKE_C_COMPILER   "${TOOLCHAIN_PREFIX}gcc.exe")
    set(CMAKE_ASM_COMPILER "${TOOLCHAIN_PREFIX}gcc.exe")
    set(CMAKE_OBJCOPY      "${TOOLCHAIN_PREFIX}objcopy.exe")
    set(CMAKE_SIZE         "${TOOLCHAIN_PREFIX}size.exe")
else()
    set(CMAKE_C_COMPILER   "${TOOLCHAIN_PREFIX}gcc")
    set(CMAKE_ASM_COMPILER "${TOOLCHAIN_PREFIX}gcc")
    set(CMAKE_OBJCOPY      "${TOOLCHAIN_PREFIX}objcopy")
    set(CMAKE_SIZE         "${TOOLCHAIN_PREFIX}size")
endif()

project(cube_stm32g431 C ASM)

set(CUBE_ROOT "C:/ST/STM32Cube" CACHE PATH "Path to STM32Cube SDK root")
set(HAL_DIR "${CUBE_ROOT}/stm32g4xx_hal_driver")
set(CMSIS_DEV_DIR "${CUBE_ROOT}/cmsis_device_g4")
set(CMSIS_CORE_DIR "${CUBE_ROOT}/CMSIS_5/CMSIS/Core")
set(FREERTOS_DIR "${CUBE_ROOT}/FreeRTOS-Kernel")

set(MCU_FLAGS
    -mcpu=cortex-m4
    -mthumb
    -mfpu=fpv4-sp-d16
    -mfloat-abi=hard
)

set(COMMON_DEFS
    -DSTM32G431xx
    -DUSE_HAL_DRIVER
)

set(HAL_SRCS
    ${HAL_DIR}/Src/stm32g4xx_hal.c
    ${HAL_DIR}/Src/stm32g4xx_hal_adc.c
    ${HAL_DIR}/Src/stm32g4xx_hal_adc_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_cortex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_dma.c
    ${HAL_DIR}/Src/stm32g4xx_hal_dma_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_exti.c
    ${HAL_DIR}/Src/stm32g4xx_hal_flash.c
    ${HAL_DIR}/Src/stm32g4xx_hal_flash_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_gpio.c
    ${HAL_DIR}/Src/stm32g4xx_hal_i2c.c
    ${HAL_DIR}/Src/stm32g4xx_hal_i2c_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_pwr.c
    ${HAL_DIR}/Src/stm32g4xx_hal_pwr_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_rcc.c
    ${HAL_DIR}/Src/stm32g4xx_hal_rcc_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_spi.c
    ${HAL_DIR}/Src/stm32g4xx_hal_spi_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_tim.c
    ${HAL_DIR}/Src/stm32g4xx_hal_tim_ex.c
    ${HAL_DIR}/Src/stm32g4xx_hal_uart.c
    ${HAL_DIR}/Src/stm32g4xx_hal_uart_ex.c
)

set(FREERTOS_SRCS
    ${FREERTOS_DIR}/list.c
    ${FREERTOS_DIR}/queue.c
    ${FREERTOS_DIR}/tasks.c
    ${FREERTOS_DIR}/timers.c
    ${FREERTOS_DIR}/event_groups.c
    ${FREERTOS_DIR}/portable/MemMang/heap_4.c
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F/port.c
)

set(APP_SRCS
    Src/startup_stm32g431xx.s
    Src/system_stm32g4xx.c
    Src/stm32g4xx_it.c
    Src/main.c
)

add_executable(${PROJECT_NAME}.elf
    ${APP_SRCS}
    ${HAL_SRCS}
    ${FREERTOS_SRCS}
)

target_include_directories(${PROJECT_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV_DIR}/Include
    ${CMSIS_CORE_DIR}/Include
    ${FREERTOS_DIR}/include
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F
)

target_compile_definitions(${PROJECT_NAME}.elf PRIVATE
    STM32G431xx
    USE_HAL_DRIVER
)

target_compile_options(${PROJECT_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -Wall
    -Wextra
    -Wno-unused-parameter
    -ffunction-sections
    -fdata-sections
    -std=gnu11
)

target_link_options(${PROJECT_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -T${CMAKE_CURRENT_SOURCE_DIR}/linker.ld
    -specs=nano.specs
    -specs=nosys.specs
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_CURRENT_BINARY_DIR}/${PROJECT_NAME}.map
)

add_custom_command(TARGET ${PROJECT_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${PROJECT_NAME}.elf> ${CMAKE_CURRENT_BINARY_DIR}/${PROJECT_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${PROJECT_NAME}.elf>
    COMMENT "Generating .bin and printing ELF size"
)

# Extended bare-HAL peripheral test firmware (no FreeRTOS)
set(EXT_TARGET_NAME ${PROJECT_NAME}_ext)

add_executable(${EXT_TARGET_NAME}.elf
    Src/startup_stm32g431xx.s
    Src/system_stm32g4xx.c
    Src/stm32g4xx_it_ext.c
    Src/main_ext.c
    ${HAL_SRCS}
)

target_include_directories(${EXT_TARGET_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV_DIR}/Include
    ${CMSIS_CORE_DIR}/Include
)

target_compile_definitions(${EXT_TARGET_NAME}.elf PRIVATE
    STM32G431xx
    USE_HAL_DRIVER
)

target_compile_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -Wall
    -Wextra
    -Wno-unused-parameter
    -ffunction-sections
    -fdata-sections
    -std=gnu11
)

target_link_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -T${CMAKE_CURRENT_SOURCE_DIR}/linker.ld
    -specs=nano.specs
    -specs=nosys.specs
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_CURRENT_BINARY_DIR}/${EXT_TARGET_NAME}.map
)

add_custom_command(TARGET ${EXT_TARGET_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${EXT_TARGET_NAME}.elf> ${CMAKE_CURRENT_BINARY_DIR}/${EXT_TARGET_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${EXT_TARGET_NAME}.elf>
    COMMENT "Generating ${EXT_TARGET_NAME}.bin and printing ELF size"
)
