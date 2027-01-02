cmake_minimum_required(VERSION 3.20)

set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

# Allow passing -DARM_TOOLCHAIN_BIN=C:/ArmToolchain/.../bin
set(ARM_TOOLCHAIN_BIN "" CACHE PATH "Directory containing arm-none-eabi-gcc")

if(CMAKE_HOST_WIN32)
  set(TOOLCHAIN_EXT ".exe")
else()
  set(TOOLCHAIN_EXT "")
endif()

if(ARM_TOOLCHAIN_BIN)
  set(TOOLCHAIN_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
else()
  set(TOOLCHAIN_PREFIX "arm-none-eabi-")
endif()

set(CMAKE_C_COMPILER   "${TOOLCHAIN_PREFIX}gcc${TOOLCHAIN_EXT}"     CACHE FILEPATH "" FORCE)
set(CMAKE_ASM_COMPILER "${TOOLCHAIN_PREFIX}gcc${TOOLCHAIN_EXT}"     CACHE FILEPATH "" FORCE)
set(CMAKE_OBJCOPY      "${TOOLCHAIN_PREFIX}objcopy${TOOLCHAIN_EXT}" CACHE FILEPATH "" FORCE)
set(CMAKE_SIZE         "${TOOLCHAIN_PREFIX}size${TOOLCHAIN_EXT}"    CACHE FILEPATH "" FORCE)

project(cube_stm32f103 C ASM)

set(CUBE_ROOT "C:/ST/STM32Cube" CACHE PATH "Root directory containing STM32Cube SDK clones")
set(HAL_DIR      "${CUBE_ROOT}/stm32f1xx_hal_driver")
set(CMSIS_DEV    "${CUBE_ROOT}/cmsis_device_f1")
set(CMSIS_CORE   "${CUBE_ROOT}/CMSIS_5/CMSIS/Core")
set(FREERTOS_DIR "${CUBE_ROOT}/FreeRTOS-Kernel")

set(MCU_FLAGS
  -mcpu=cortex-m3
  -mthumb
  -mfloat-abi=soft
)

set(HAL_SOURCES
  "${HAL_DIR}/Src/stm32f1xx_hal.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_adc.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_adc_ex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_cortex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_dma.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_exti.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_flash.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_flash_ex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_gpio.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_gpio_ex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_i2c.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_pwr.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_rcc.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_rcc_ex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_spi.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_tim.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_tim_ex.c"
  "${HAL_DIR}/Src/stm32f1xx_hal_uart.c"
)

set(FREERTOS_SOURCES
  "${FREERTOS_DIR}/list.c"
  "${FREERTOS_DIR}/queue.c"
  "${FREERTOS_DIR}/tasks.c"
  "${FREERTOS_DIR}/timers.c"
  "${FREERTOS_DIR}/portable/MemMang/heap_4.c"
  "${FREERTOS_DIR}/portable/GCC/ARM_CM3/port.c"
)

add_executable(cube_stm32f103.elf
  Src/startup_stm32f103xb.s
  Src/system_stm32f1xx.c
  Src/stm32f1xx_it.c
  Src/main.c
  ${HAL_SOURCES}
  ${FREERTOS_SOURCES}
)

target_include_directories(cube_stm32f103.elf PRIVATE
  Inc
  "${HAL_DIR}/Inc"
  "${HAL_DIR}/Inc/Legacy"
  "${CMSIS_DEV}/Include"
  "${CMSIS_CORE}/Include"
  "${FREERTOS_DIR}/include"
  "${FREERTOS_DIR}/portable/GCC/ARM_CM3"
)

target_compile_definitions(cube_stm32f103.elf PRIVATE
  USE_HAL_DRIVER
  STM32F103xB
  HSE_VALUE=8000000U
  HSI_VALUE=8000000U
)

target_compile_options(cube_stm32f103.elf PRIVATE
  ${MCU_FLAGS}
  -Og
  -g3
  -Wall
  -Wextra
  -Wno-unused-parameter
  -ffunction-sections
  -fdata-sections
  $<$<COMPILE_LANGUAGE:C>:-std=c11>
)

target_link_options(cube_stm32f103.elf PRIVATE
  ${MCU_FLAGS}
  -T${CMAKE_CURRENT_SOURCE_DIR}/linker.ld
  -specs=nano.specs
  -specs=nosys.specs
  -Wl,--gc-sections
  -Wl,-Map=${CMAKE_CURRENT_BINARY_DIR}/cube_stm32f103.map
  -Wl,--print-memory-usage
)

add_custom_command(TARGET cube_stm32f103.elf POST_BUILD
  COMMAND "${CMAKE_OBJCOPY}" -O binary "$<TARGET_FILE:cube_stm32f103.elf>" "${CMAKE_CURRENT_BINARY_DIR}/cube_stm32f103.bin"
  COMMAND "${CMAKE_SIZE}" "$<TARGET_FILE:cube_stm32f103.elf>"
  COMMENT "Generating cube_stm32f103.bin and printing size"
)

# Extended bare-HAL peripheral test firmware (no FreeRTOS)
add_executable(cube_stm32f103_ext.elf
  Src/startup_stm32f103xb.s
  Src/system_stm32f1xx.c
  Src/stm32f1xx_it_ext.c
  Src/main_ext.c
  ${HAL_SOURCES}
)

target_include_directories(cube_stm32f103_ext.elf PRIVATE
  Inc
  "${HAL_DIR}/Inc"
  "${HAL_DIR}/Inc/Legacy"
  "${CMSIS_DEV}/Include"
  "${CMSIS_CORE}/Include"
)

target_compile_definitions(cube_stm32f103_ext.elf PRIVATE
  USE_HAL_DRIVER
  STM32F103xB
  HSE_VALUE=8000000U
  HSI_VALUE=8000000U
)

target_compile_options(cube_stm32f103_ext.elf PRIVATE
  ${MCU_FLAGS}
  -Og
  -g3
  -Wall
  -Wextra
  -Wno-unused-parameter
  -ffunction-sections
  -fdata-sections
  $<$<COMPILE_LANGUAGE:C>:-std=c11>
)

target_link_options(cube_stm32f103_ext.elf PRIVATE
  ${MCU_FLAGS}
  -T${CMAKE_CURRENT_SOURCE_DIR}/linker.ld
  -specs=nano.specs
  -specs=nosys.specs
  -Wl,--gc-sections
  -Wl,-Map=${CMAKE_CURRENT_BINARY_DIR}/cube_stm32f103_ext.map
  -Wl,--print-memory-usage
)

add_custom_command(TARGET cube_stm32f103_ext.elf POST_BUILD
  COMMAND "${CMAKE_OBJCOPY}" -O binary "$<TARGET_FILE:cube_stm32f103_ext.elf>" "${CMAKE_CURRENT_BINARY_DIR}/cube_stm32f103_ext.bin"
  COMMAND "${CMAKE_SIZE}" "$<TARGET_FILE:cube_stm32f103_ext.elf>"
  COMMENT "Generating cube_stm32f103_ext.bin and printing size"
)
