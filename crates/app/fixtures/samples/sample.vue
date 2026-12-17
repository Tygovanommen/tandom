<script setup lang="ts">
import { ref } from "vue";

const count = ref(0);
</script>

<template>
  <button class="counter" @click="count++">Clicked {{ count }} times</button>
</template>

<style scoped>
.counter {
  color: #7aa7ff;
}
</style>
